//! 对话框窗口：桌宠事件循环上的第二个 winit 窗口 + egui 手动集成。
//!
//! 这是 eframe 内部胶水的最小手写版——桌宠主窗是裸 winit + wgpu 手写应用，
//! 没有 eframe 可挂（eframe 的多视口只服务于它自己起的窗口）：
//! - 事件：[`egui_winit::State`]（winit 窗口事件 → egui `RawInput`，平台输出
//!   → 光标/剪贴板/输入法候选窗定位）；
//! - 渲染：[`egui_wgpu::Renderer`]（egui 图元 → 本窗独立的 wgpu 25 上下文。
//!   egui-wgpu 自带的 wgpu 25 与桌宠本体的 wgpu 30 是两个 crate 版本、两套
//!   上下文，对象互不共享；对话框是普通不透明窗，用不上桌宠的
//!   DirectComposition 透明合成）。
//!
//! 帧调度（没有事件循环代理，egui 的 `request_repaint` 叫不醒 winit）：
//! 主循环每圈 [`App::chat_service`](crate::app::App) 问一句「该重绘了吗」——
//! egui 侧的重绘请求（立即/延时，经 [`egui::Context::set_request_repaint_callback`]）
//! 记到 [`Self::repaint_at`]，到点才 [`Window::request_redraw`]；静止的对话窗
//! 零帧（待机不烧 CPU/GPU）。窗口事件带来的重绘请求由事件路由即时排帧。
//!
//! 显隐铁律（winit 0.30）：隐藏窗口不跑帧——任何「等下一帧再处理」的逻辑在
//! 隐藏态都是死路。关闭钮（X）/「隐藏」钮只翻期望位，真实窗口句柄的显隐
//! 由 `chat_service` 用 [`Window::set_visible`] 直接处置，不经 egui 视口命令。
//!
//! 取帧超时退避：表面的 `get_current_texture` 在交换链停摆时（窗口被完全
//! 遮挡/隐藏等）会把调用线程**整秒阻塞**后才返回 `Timeout`（wgpu dx12 的
//! 帧等待超时是 1s）——而本窗跑在桌宠主线程上，超时一次桌宠就卡死一秒。
//! 所以超时后进入退避：丢掉 egui 的续帧请求（否则「延时请求→超时→再排帧」
//! 把桌宠卡成节拍器），期间攒下的真实事件（回复到达/输入）合并成退避后的
//! 一帧。其余出帧错误（交换链失效/显存耗尽等）按 [`fail_retry_delay`] 指数
//! 退避重试，日志只在进入失败态时打一次——持续失效不满帧空转、不刷屏。
//!
//! 测试见 `tests.rs`（落位纯函数 + 退避时长）。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui_wgpu::wgpu;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::window::{Window, WindowId, WindowLevel};

use crate::chat::{self, lock_core, Role};

/// 窗口标题（诊断/测试按标题定位窗口）
pub(crate) const TITLE: &str = "桌宠对话";
/// 窗口尺寸（逻辑像素）
const WIDTH: f32 = 380.0;
const HEIGHT: f32 = 520.0;
/// 窗口最小尺寸（逻辑像素）：再小输入区就摆不下
const MIN_WIN_W: f32 = 260.0;
const MIN_WIN_H: f32 = 200.0;
/// 取帧超时后的退避时长
const STALL_BACKOFF_MS: u64 = 2000;
/// 对话窗与桌宠的间隙（物理像素）
const SIDE_GAP: i64 = 12;
/// 窗高超过显示器时给系统留的余量（标题栏/任务栏，物理像素）
const MON_MARGIN: u32 = 48;
/// 矮屏让高后的窗高下限（再矮就没法用了，宁可底边出屏）
const MIN_HEIGHT: u32 = 240;

const ONLINE: egui::Color32 = egui::Color32::from_rgb(76, 175, 80);
const OFFLINE: egui::Color32 = egui::Color32::from_rgb(255, 152, 0);

/// 出帧失败重试的起始延时（取帧超时不走它——那次调用本身已被整秒阻塞，
/// 固定退避 [`STALL_BACKOFF_MS`]）
const FAIL_RETRY_MS: u64 = 100;

/// 连续出帧失败的重试延时：指数退避、封顶 [`STALL_BACKOFF_MS`]。
/// `streak` = 此前连续失败次数。
fn fail_retry_delay(streak: u32) -> Duration {
    Duration::from_millis(
        FAIL_RETRY_MS
            .saturating_mul(1 << streak.min(5))
            .min(STALL_BACKOFF_MS),
    )
}

/// 首次创建的落位参照（物理像素，桌面坐标）：桌宠窗口矩形 + 归属显示器矩形
#[derive(Clone, Copy, Debug)]
pub(crate) struct Anchor {
    /// (x, y, w, h)
    pub pet: (i32, i32, u32, u32),
    /// (x, y, w, h)；未就绪时全零
    pub monitor: (i32, i32, u32, u32),
}

/// 一帧 UI 期间攒下的动作（锁共享态的操作一律放到 `ctx.run` 之外执行——
/// UI 闭包内持着共享态锁读历史，锁守卫不得跨进 `send_msg`）
#[derive(Default)]
struct RunUi {
    send: bool,
    hide: bool,
}

pub(crate) struct ChatWin {
    window: Arc<Window>,
    /// 输入框内容
    input: String,
    /// 呼出后的首帧把输入框置焦（手动集成没有「新窗自然落焦到输入框」，
    /// 不置焦的话呼出后要先点一下输入框才能打字）
    focus_pending: bool,
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    egui_ctx: egui::Context,
    winit_state: egui_winit::State,
    renderer: egui_wgpu::Renderer,
    /// egui 请求的下次重绘时刻（None = 无挂起请求）；egui 的重绘回调写入，
    /// 主循环 `repaint_due` 读
    repaint_at: Arc<Mutex<Option<Instant>>>,
    /// 视口信息是否已按「刚建窗」语义初始化过
    viewport_inited: bool,
    /// 上一帧画下的通道在线态（在线态在 egui 帧之外变化，egui 不知道状态条
    /// 该换色——`sync_online` 比对后补排一帧）
    online_drawn: Option<bool>,
    /// 取帧超时后的退避截止（见模块头「取帧超时退避」）；None = 表面正常
    stall_until: Option<Instant>,
    /// 退避期间攒下的帧需求（到点补一帧）
    frame_pending: bool,
    /// 连续出帧失败次数（出帧成功归零；见 [`fail_retry_delay`]）
    fail_streak: u32,
}

/// 落位纯函数：对话窗贴在桌宠**旁边**——底边对齐桌宠脚底，优先右侧、右侧
/// 放不下换左侧、两侧都放不下贴显示器左缘；纵向超出显示器时夹回屏内。
/// 居中摆放会盖住桌宠本体和头顶气泡（双窗同为置顶层级，后激活的在上，
/// 而桌宠默认站在屏幕底部中央）——旁置是从根上避开，不依赖 z 序。
/// 窗口比显示器还高时顶对齐（底边出屏，不再上推）。
pub(crate) fn place_window(
    pet: (i32, i32, u32, u32),
    monitor: (i32, i32, u32, u32),
    size: (u32, u32),
) -> (i32, i32) {
    let (px, py, pw, ph) = (
        i64::from(pet.0),
        i64::from(pet.1),
        i64::from(pet.2),
        i64::from(pet.3),
    );
    let (mx, my, mw, mh) = (
        i64::from(monitor.0),
        i64::from(monitor.1),
        i64::from(monitor.2),
        i64::from(monitor.3),
    );
    let (w, h) = (i64::from(size.0), i64::from(size.1));
    let mon_right = mx + mw;
    let mon_bottom = my + mh;

    let right_x = px + pw + SIDE_GAP;
    let left_x = px - SIDE_GAP - w;
    let x = if right_x + w <= mon_right {
        right_x
    } else if left_x >= mx {
        left_x
    } else {
        mx
    };

    let mut y = py + ph - h; // 底边对齐桌宠脚底
    if y + h > mon_bottom {
        y = mon_bottom - h;
    }
    if y < my {
        y = my;
    }
    (x as i32, y as i32)
}

/// 首次创建的窗高（物理像素）：逻辑高 × 缩放；显示器高不足以整窗放下时
/// 让到「屏高 − 余量」（留出下限防极端小值；显示器未就绪=全零时不限高）。
fn initial_height(monitor_h: u32, scale: f64) -> u32 {
    let h = (f64::from(HEIGHT) * scale).round().max(1.0) as u32;
    if monitor_h == 0 {
        return h;
    }
    h.min(monitor_h.saturating_sub(MON_MARGIN).max(MIN_HEIGHT))
}

/// 窗口初始尺寸（物理像素）
fn initial_size(monitor_h: u32, scale: f64) -> (u32, u32) {
    let w = (f64::from(WIDTH) * scale).round().max(1.0) as u32;
    (w, initial_height(monitor_h, scale))
}

/// 建本窗独立的 wgpu 上下文：优先 DX12（与桌宠本体同后端，本机已验证），
/// 拿不到适配器再放开全部后端（远程桌面/无显卡环境兜底）。表面与实例绑定，
/// 换后端要连表面一起重建。
fn init_gpu(
    window: &Arc<Window>,
) -> Result<
    (
        wgpu::Surface<'static>,
        wgpu::Adapter,
        wgpu::Device,
        wgpu::Queue,
    ),
    String,
> {
    let mut last = String::from("未尝试任何后端");
    for backends in [wgpu::Backends::DX12, wgpu::Backends::all()] {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends,
            ..Default::default()
        });
        let surface = instance
            .create_surface(window.clone())
            .map_err(|e| format!("create_surface({backends:?}): {e}"))?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
        }));
        let adapter = match adapter {
            Ok(adapter) => adapter,
            Err(e) => {
                last = format!("{backends:?}: 无可用显卡适配器（{e}）");
                continue;
            }
        };
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("pet-chat-device"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default(),
            memory_hints: wgpu::MemoryHints::default(),
            trace: wgpu::Trace::Off,
        }))
        .map_err(|e| format!("request_device({backends:?}): {e}"))?;
        return Ok((surface, adapter, device, queue));
    }
    Err(last)
}

impl ChatWin {
    /// 建窗 + 建上下文。**建即显示**：没有「隐藏拉起、呼出再显示」的环节，
    /// 也就没有那段窗口提前在屏的闪现。失败返回原因（调用方回滚期望位）。
    pub(crate) fn create(el: &ActiveEventLoop, anchor: &Anchor, dpi: f64) -> Result<Self, String> {
        let t0 = Instant::now();
        let scale = if dpi.is_finite() && dpi > 0.0 {
            dpi
        } else {
            1.0
        };
        let (w, h) = initial_size(anchor.monitor.3, scale);
        let (x, y) = place_window(anchor.pet, anchor.monitor, (w, h));
        let attrs = Window::default_attributes()
            .with_title(TITLE)
            .with_inner_size(PhysicalSize::new(w, h))
            .with_min_inner_size(PhysicalSize::new(
                (f64::from(MIN_WIN_W) * scale).round().max(1.0) as u32,
                (f64::from(MIN_WIN_H) * scale).round().max(1.0) as u32,
            ))
            .with_position(PhysicalPosition::new(x, y))
            .with_window_level(WindowLevel::AlwaysOnTop) // 与桌宠一致：干别的事也能看到回复
            .with_active(true);
        let window = Arc::new(
            el.create_window(attrs)
                .map_err(|e| format!("create_window: {e}"))?,
        );
        // 宿主进程是 nemesisbot.exe：不设的话任务栏/Alt-Tab 用的是宿主图标
        window.set_window_icon(Some(crate::app::pet_window_icon()));

        let (surface, adapter, device, queue) = init_gpu(&window)?;
        let caps = surface.get_capabilities(&adapter);
        // egui-wgpu 首选伽马空间格式（着色器里做线性→伽马）；全拿不到时
        // 退回首个可用格式
        let Some(&fallback) = caps.formats.first() else {
            return Err("表面无可用像素格式".into());
        };
        let format = egui_wgpu::preferred_framebuffer_format(&caps.formats).unwrap_or(fallback);
        let mut config = surface
            .get_default_config(&adapter, w, h)
            .ok_or("表面不被所选适配器支持")?;
        config.format = format;
        config.view_formats = vec![format];
        surface.configure(&device, &config);

        let egui_ctx = egui::Context::default();
        install_cjk_font(&egui_ctx);
        // 正文 14px（egui 默认 12.5px 中文偏小）
        egui_ctx.style_mut(|style| {
            style
                .text_styles
                .insert(egui::TextStyle::Body, egui::FontId::proportional(14.0));
            style
                .text_styles
                .insert(egui::TextStyle::Button, egui::FontId::proportional(14.0));
        });
        // 重绘请求出口：egui 叫 request_repaint(_after) 时记下到点时刻，
        // 主循环 chat_service 到点排帧（见模块头「帧调度」）
        let repaint_at: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
        {
            let slot = Arc::clone(&repaint_at);
            egui_ctx.set_request_repaint_callback(move |info| {
                *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now() + info.delay);
            });
        }
        let winit_state = egui_winit::State::new(
            egui_ctx.clone(),
            egui::ViewportId::ROOT,
            window.as_ref(),
            Some(window.scale_factor() as f32),
            window.theme(),
            Some(device.limits().max_texture_dimension_2d as usize),
        );
        let renderer = egui_wgpu::Renderer::new(&device, format, None, 1, true);

        crate::log::info(&format!(
            "[diag] chatwin created pos=({x},{y}) size={w}x{h} scale={scale} fmt={format:?} in {}ms",
            t0.elapsed().as_millis()
        ));
        Ok(Self {
            window,
            input: String::new(),
            focus_pending: true,
            surface,
            device,
            queue,
            config,
            egui_ctx,
            winit_state,
            renderer,
            repaint_at,
            viewport_inited: false,
            online_drawn: None,
            stall_until: None,
            frame_pending: false,
            fail_streak: 0,
        })
    }

    pub(crate) fn id(&self) -> WindowId {
        self.window.id()
    }

    pub(crate) fn is_visible(&self) -> bool {
        self.window.is_visible().unwrap_or(false)
    }

    /// 是否最小化（最小化时不出帧——见模块头「取帧超时退避」；还原时的
    /// Resized 事件会补一帧）
    pub(crate) fn is_minimized(&self) -> bool {
        self.window.is_minimized().unwrap_or(false)
    }

    /// 显隐对齐（`chat_service` 调）：显示后把输入框置焦 + 排一帧（隐藏期间
    /// 画面可能已被系统丢弃）。
    pub(crate) fn set_visible(&mut self, visible: bool) {
        if visible {
            self.focus_pending = true;
        }
        self.window.set_visible(visible);
        if visible {
            // 呼出即可打字：窗口键盘焦点 + 首帧输入框置焦。双击桌宠/右键菜单
            // 发生在本进程的桌宠窗口上（本进程即前台进程），前台权限成立。
            // 用户手动最小化过的话先还原——winit 的显示/置焦对最小化窗口都
            // 不动手（`ShowWindow(SW_SHOW)` 保持最小化态、`focus_window` 直接
            // 跳过），不还原就是「双击了却什么都不出来」。还原必须排在显示
            // 之后：隐藏态下 `SW_RESTORE` 会连带把窗口显示出来，winit 的
            // VISIBLE 标志就跟不上
            if self.is_minimized() {
                self.window.set_minimized(false);
            }
            self.window.focus_window();
            self.request_redraw();
        }
    }

    pub(crate) fn request_redraw(&self) {
        self.window.request_redraw();
    }

    /// 主循环问询：egui 是否有到点的重绘请求（取帧超时退避中 = 到点且期间
    /// 攒下了帧需求）
    pub(crate) fn repaint_due(&self) -> bool {
        match self.stall_until {
            Some(t) => Instant::now() >= t && self.frame_pending,
            None => self
                .repaint_at
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some_and(|t| Instant::now() >= t),
        }
    }

    /// 挂起的重绘时刻（egui 的延时请求 / 退避后补帧）；None = 无挂起请求。
    /// 主循环据此收紧 `WaitUntil` 闹钟——桌宠空闲时是 50ms 节流，不收紧的话
    /// 对话窗的延时帧（滚动动画等）最晚要迟到 50ms
    pub(crate) fn repaint_deadline(&self) -> Option<Instant> {
        if let Some(t) = self.stall_until {
            return self.frame_pending.then_some(t);
        }
        *self.repaint_at.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 通道在线态同步：与上一帧画的不一致就排一帧（状态条换色）。主循环
    /// 每圈调——在线态是进程级原子位（[`crate::ws_link::link_online`]，auth
    /// 面置位），链路连上/断开都发生在 egui 帧之外。传入值必须与 [`Self::redraw`]
    /// 画状态条用的是同一个源，否则状态变了不补帧、状态没变却每圈误排帧。
    pub(crate) fn sync_online(&mut self, online: bool) {
        if self.online_drawn != Some(online) {
            self.request_redraw();
        }
    }

    /// 对话窗事件（非重绘类）。返回 true = 需要重绘（调用方 `request_redraw`）。
    /// 重绘事件由调用方直接转 [`Self::redraw`]。
    pub(crate) fn on_window_event(&mut self, event: &WindowEvent) -> bool {
        match event {
            WindowEvent::Resized(size) => {
                self.resize(size.width, size.height);
                true
            }
            // 用户点 X = 收起（历史保留）。winit 收到关闭请求不会自行销毁
            // 窗口（须显式 Window::close），期望位落 false 后由 chat_service
            // 隐藏真实窗口；不转给 egui——egui 的 close_requested 只会再走回
            // 这条处置，两处裁决不如一处。
            WindowEvent::CloseRequested => {
                chat::close();
                false
            }
            // 重新获焦：把输入框接回焦点。egui 在窗口失焦时收走控件焦点
            // （切走再切回，不接管的话要先点一下输入框才能打字）
            WindowEvent::Focused(true) => {
                self.focus_pending = true;
                self.winit_state
                    .on_window_event(&self.window, event)
                    .repaint
            }
            // 其余（含 ScaleFactorChanged——winit 在 WM_DPICHANGED 里已按「逻辑
            // 尺寸不变」重设窗口尺寸，egui-winit 同步 pixels_per_point）
            _ => {
                self.winit_state
                    .on_window_event(&self.window, event)
                    .repaint
            }
        }
    }

    /// 表面重配（尺寸变化/DPI 变化都会带 Resized）。最小化时尺寸为 0——
    /// 保留旧配置（0 尺寸重配是校验错误），还原时的下一次 Resized 再配。
    fn resize(&mut self, w: u32, h: u32) {
        if w == 0 || h == 0 {
            return;
        }
        if w == self.config.width && h == self.config.height {
            return;
        }
        self.config.width = w;
        self.config.height = h;
        self.surface.configure(&self.device, &self.config);
    }

    /// 渲染一帧（`RedrawRequested`）。最小化/隐藏/零尺寸不画——隐藏与最小化
    /// 的窗口交换链不出帧，硬取就是整秒阻塞后超时。
    pub(crate) fn redraw(&mut self) {
        // 取帧超时退避中：这一帧攒着不画（到点由 chat_service 补）
        if let Some(t) = self.stall_until {
            if Instant::now() < t {
                self.frame_pending = true;
                return;
            }
            self.stall_until = None;
        }
        if self.is_minimized() || !self.is_visible() {
            return;
        }
        let size = self.window.inner_size();
        if size.width == 0 || size.height == 0 {
            return;
        }
        if size.width != self.config.width || size.height != self.config.height {
            self.resize(size.width, size.height);
        }

        // ---- egui 一帧 ----
        // 视口信息（尺寸/位置/DPI/焦点）刷新：eframe 同款，须在 take_egui_input 之前
        {
            let raw = self.winit_state.egui_input_mut();
            let info = raw.viewports.entry(egui::ViewportId::ROOT).or_default();
            egui_winit::update_viewport_info(
                info,
                &self.egui_ctx,
                &self.window,
                !self.viewport_inited,
            );
        }
        self.viewport_inited = true;
        let raw_input = self.winit_state.take_egui_input(&self.window);
        *self.repaint_at.lock().unwrap_or_else(|e| e.into_inner()) = None;
        // B2 起在线态唯一真相源 = 统一通道反连 auth 面（行协议通道握手
        // 零消费方，server::CHANNELS 恒 0）
        let online = crate::ws_link::link_online();
        let mut run = RunUi::default();
        let ctx = self.egui_ctx.clone();
        let full_output = ctx.run(raw_input, |ctx| self.ui(ctx, online, &mut run));
        // 状态条这一帧已按 online 画过：后续的出帧失败只是「这一帧没人看」，
        // 不能记成「未同步」——否则窗口被遮挡期间每圈都要再试一帧（每帧
        // 整秒超时，桌宠卡死）
        self.online_drawn = Some(online);

        // ---- 帧内攒下的动作（锁共享态，出 UI 闭包再执行）----
        // 放在出帧之前：出帧失败（表面停摆/交换链失效）时用户这一下点击不能
        // 跟着帧一起丢。状态是在 egui 帧之外改的（入史/清输入框/置待回复位），
        // egui 不知道画面该更新——发送成功后必须补排一帧
        let again = if run.send && chat::send_msg(&self.input) {
            self.input.clear();
            true
        } else {
            false
        };
        if run.hide {
            chat::close();
        }

        // ---- 上传 ----
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("pet-chat-encoder"),
            });
        for (id, delta) in &full_output.textures_delta.set {
            self.renderer
                .update_texture(&self.device, &self.queue, *id, delta);
        }
        for id in &full_output.textures_delta.free {
            self.renderer.free_texture(id);
        }
        self.winit_state
            .handle_platform_output(&self.window, full_output.platform_output);
        let clipped = self
            .egui_ctx
            .tessellate(full_output.shapes, full_output.pixels_per_point);
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [self.config.width, self.config.height],
            pixels_per_point: full_output.pixels_per_point,
        };
        self.renderer
            .update_buffers(&self.device, &self.queue, &mut encoder, &clipped, &screen);

        // ---- 出帧 ----
        let frame = match self.surface.get_current_texture() {
            Ok(frame) => frame,
            Err(e @ (wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated)) => {
                // 交换链失效（驱动重置/DPI 切换）：重配后隔退避时长再试
                let delay = fail_retry_delay(self.fail_streak);
                self.note_fail(
                    &format!("[diag] chatwin surface {e:?}，重配后 {delay:?} 重试"),
                    delay,
                );
                self.surface.configure(&self.device, &self.config);
                return;
            }
            Err(wgpu::SurfaceError::Timeout) => {
                // 表面停摆（窗口被完全遮挡等）：调用方刚被整秒阻塞过。进入
                // 退避（见模块头「取帧超时退避」）——这一帧里用户发出去的消息
                // 没画出来，算一笔待补的帧
                self.stall_until = Some(Instant::now() + Duration::from_millis(STALL_BACKOFF_MS));
                self.note_fail(
                    &format!("[diag] chatwin 取帧超时（表面停摆），退避 {STALL_BACKOFF_MS}ms"),
                    Duration::from_millis(STALL_BACKOFF_MS),
                );
                self.frame_pending = again;
                return;
            }
            Err(e) => {
                // 其他错误（显存耗尽/设备重置通告等）：丢弃本帧，退避后重试
                // ——不排的话 egui 这帧攒下的重绘请求一起丢了，画面停在旧帧
                let delay = fail_retry_delay(self.fail_streak);
                self.note_fail(
                    &format!("[diag] chatwin 取帧失败 {e:?}，{delay:?} 后重试"),
                    delay,
                );
                return;
            }
        };
        // 背景色 = egui 窗口底色（伽马空间字节直给——表面是非 sRGB 格式，
        // 着色器同样把 egui 颜色按伽马空间写出，清屏与之保持一致）
        let bg = self.egui_ctx.style().visuals.window_fill();
        let clear = wgpu::Color {
            r: f64::from(bg.r()) / 255.0,
            g: f64::from(bg.g()) / 255.0,
            b: f64::from(bg.b()) / 255.0,
            a: 1.0,
        };
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        {
            let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("pet-chat-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(clear),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            self.renderer
                .render(&mut pass.forget_lifetime(), &clipped, &screen);
        }
        self.queue.submit(Some(encoder.finish()));
        frame.present();
        self.frame_pending = false;
        self.fail_streak = 0;

        // ---- 续帧判定 ----
        // 发送成功（共享态变了）立即补一帧，压过本帧攒下的延时请求；egui 的
        // 重绘请求（立即/延时）经回调记到 repaint_at，另有一条「请求过一次
        // 就连出两帧」的续帧路径（outstanding）上延迟槽已占、帧内的新延时
        // 请求不会再触达回调——此时按立即重绘补上。
        let mut at = self.repaint_at.lock().unwrap_or_else(|e| e.into_inner());
        if again
            || (at.is_none()
                && self
                    .egui_ctx
                    .has_requested_repaint_for(&egui::ViewportId::ROOT))
        {
            *at = Some(Instant::now());
        }
    }

    /// 出帧失败记账（三类失败共用）：到点由 `chat_service` 补一帧；日志只在
    /// **进入**失败态时打一次——持续失效（显卡设备被移除后每次取帧都报
    /// `Lost`）时退避重试不刷屏
    fn note_fail(&mut self, what: &str, delay: Duration) {
        if self.fail_streak == 0 {
            crate::log::info(what);
        }
        self.fail_streak = self.fail_streak.saturating_add(1);
        *self.repaint_at.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now() + delay);
    }

    /// 一帧 UI：状态条 / 输入区 / 对话历史（气泡）
    fn ui(&mut self, ctx: &egui::Context, online: bool, run: &mut RunUi) {
        let Self {
            input,
            focus_pending,
            ..
        } = self;

        // ---- 顶部状态条（通道在线态每帧直读——原来靠 3s 周期探测是因为
        //      对话框在另一个进程里；同进程后是读一个原子）----
        egui::TopBottomPanel::top("chat_status_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                let (color, label) = if online {
                    (ONLINE, "已连接网关")
                } else {
                    (OFFLINE, "网关通道未连接")
                };
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                ui.painter().circle_filled(rect.center(), 5.0, color);
                ui.label(label);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("隐藏").clicked() {
                        run.hide = true;
                    }
                });
            });
        });

        // ---- 输入区（bottom panel：先于 CentralPanel 预留空间）----
        egui::TopBottomPanel::bottom("chat_input_bar").show(ctx, |ui| {
            ui.add_space(2.0);
            if !online {
                ui.label(
                    egui::RichText::new("⚠ 网关通道未连接：消息暂时无人接收")
                        .small()
                        .color(OFFLINE),
                );
            }
            ui.horizontal(|ui| {
                let resp = ui.add(
                    egui::TextEdit::singleline(input)
                        .hint_text("输入消息，Enter 发送…")
                        .desired_width(ui.available_width() - 64.0),
                );
                if *focus_pending {
                    resp.request_focus();
                    *focus_pending = false;
                }
                let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let clicked = ui.button("发送").clicked();
                if enter || clicked {
                    run.send = true;
                    resp.request_focus();
                }
            });
            ui.add_space(2.0);
        });

        // ---- 对话历史 ----
        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical()
                .stick_to_bottom(true)
                .auto_shrink(false)
                .show(ui, |ui| {
                    ui.add_space(4.0);
                    // 手画气泡：行矩形由顶层布局每帧 allocate 重算，不建 RTL
                    // 子 ui。此前的 with_layout(right_to_left)+set_max_width 组
                    // 合在窗口显隐循环后会把 user 气泡推出裁剪区（活体验收实
                    // 录：窄窗不可见、最大化全部复现；数据面完好纯布局裁剪）。
                    // 此写法不依赖 ScrollArea 的横向记忆状态，任何窗口状态都
                    // 稳定。
                    let font = egui::TextStyle::Body.resolve(ui.style());
                    // 宽度下限保底：首帧可用宽可能异常小（坏首帧实录：短词
                    // 按 wrap 兜底一字一行），保底后布局在任何帧都成立
                    let avail = ui.available_width().max(200.0);
                    let margin = 10.0_f32; // 气泡离窗口左右缘的边距
                    let pad_x = 8.0_f32;
                    let pad_y = 6.0_f32;
                    let gap = 8.0_f32;
                    let awaiting = {
                        let core = lock_core();
                        for entry in &core.history {
                            let (fill, text_color, right_align) = match entry.role {
                                Role::User => (
                                    egui::Color32::from_rgb(46, 94, 170),
                                    egui::Color32::WHITE,
                                    true,
                                ),
                                Role::Bot => (
                                    egui::Color32::from_rgb(58, 58, 62),
                                    egui::Color32::WHITE,
                                    false,
                                ),
                            };
                            let galley = ui.painter().layout(
                                entry.text.clone(),
                                font.clone(),
                                text_color,
                                (avail - margin * 2.0) * 0.8 - pad_x * 2.0, // 文本 wrap 上限
                            );
                            let bubble_w = galley.size().x + pad_x * 2.0;
                            let bubble_h = galley.size().y + pad_y * 2.0;
                            let (row_rect, _) = ui.allocate_exact_size(
                                egui::vec2(avail, bubble_h),
                                egui::Sense::hover(),
                            );
                            let bubble_rect = if right_align {
                                egui::Rect::from_min_size(
                                    egui::pos2(
                                        row_rect.right() - margin - bubble_w,
                                        row_rect.top(),
                                    ),
                                    egui::vec2(bubble_w, bubble_h),
                                )
                            } else {
                                egui::Rect::from_min_size(
                                    egui::pos2(row_rect.left() + margin, row_rect.top()),
                                    egui::vec2(bubble_w, bubble_h),
                                )
                            };
                            ui.painter().rect_filled(bubble_rect, 6.0, fill);
                            // 文本放可选中 Label（选中/复制是 egui widget 层的
                            // 能力；painter 直绘 galley 无 Response，用户实报
                            // 「字选不中」）。手画布局保留（RTL 裁剪 bug 教训）：
                            // 底色 rect 与行占位照旧，只把文本换进绝对定位子 ui
                            // （max_rect 内缩 = 原文本 rect，wrap 宽与量宽一致）。
                            // selectable 显式给——ScrollArea 内 Label 不吃全局
                            // selectable_labels 默认，必须逐个声明。
                            ui.scope_builder(
                                egui::UiBuilder::new()
                                    .max_rect(bubble_rect.shrink2(egui::vec2(pad_x, pad_y))),
                                |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(&entry.text).color(text_color),
                                        )
                                        .selectable(true)
                                        .wrap(),
                                    );
                                },
                            );
                            ui.add_space(gap);
                        }
                        core.awaiting
                    };
                    if awaiting {
                        ui.label(egui::RichText::new("…").weak());
                    }
                    ui.add_space(4.0);
                });
        });
    }
}

impl Drop for ChatWin {
    fn drop(&mut self) {
        crate::log::info("[diag] chatwin dropped");
    }
}

/// CJK 字体安装：雅黑/黑体/宋体按序探测，命中即整族前置。原在控制台模块
/// （console.rs，B3 退役），唯一剩余消费者是对话框，就地收编。
fn install_cjk_font(ctx: &egui::Context) {
    let candidates = [
        "C:\\Windows\\Fonts\\msyh.ttc",
        "C:\\Windows\\Fonts\\msyh.ttf",
        "C:\\Windows\\Fonts\\simhei.ttf",
        "C:\\Windows\\Fonts\\simsun.ttc",
    ];
    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            let mut fonts = egui::FontDefinitions::default();
            fonts.font_data.insert(
                "cjk".into(),
                std::sync::Arc::new(egui::FontData::from_owned(bytes)),
            );
            // 雅黑放链首：拉丁/数字/标点同走雅黑，避免「中文雅黑 + 拉丁
            // Ubuntu-Light」双字体混排（实测观感字体不一致实录）。缺的字
            // 形（emoji 等）落到后续内置字体照常兜底。
            if let Some(fam) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
                fam.insert(0, "cjk".into());
            }
            if let Some(fam) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
                fam.insert(0, "cjk".into());
            }
            ctx.set_fonts(fonts);
            return;
        }
    }
}

#[cfg(test)]
mod tests;
