//! 控制台：独立进程 + eframe/egui 窗口（参考 DesktopPet 的展现形式）。
//! 通过本地 TCP JSON 协议与桌宠的动作引擎通信（见 server.rs / engine.rs）。
//! 输入框：纯文本 → 让桌宠说；以 `{` 开头 → 直接作为引擎 JSON 命令执行。

use std::io::{BufReader, Write};
use std::net::TcpStream;
use std::sync::mpsc;
use std::sync::mpsc::Receiver;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use eframe::egui;
use egui::ViewportCommand;
use serde_json::Value;

use crate::skins;

static EGUI_CTX: OnceLock<egui::Context> = OnceLock::new();

enum Msg {
    State(Value),
    Show,
    Quit,
    Disconnected,
}

/// 控制台本地镜像的状态
#[derive(Clone)]
struct St {
    status: String,
    pet_state: String,
    current: String,
    scheme: usize,
    scale: f32,
    anim_speed: f32,
    auto_roam: bool,
    autonomy: bool,
    gravity: bool,
    follow: bool,
    sound: bool,
    /// 全局穿透开关（与桌宠 Shared.click_through 同步）
    click_through: bool,
    /// 总在最前（与桌宠 Shared.always_on_top 同步）
    always_on_top: bool,
    /// 开机自启（与桌宠 Shared.auto_run 同步）
    auto_run: bool,
    /// 托管形态（桌宠由网关侧插件壳拉起）：开机自启不可用，复选框置灰
    managed: bool,
    /// 全局热键实际生效键（None 时显示占位）
    hotkey: String,
    /// 热键编辑缓冲（用户输入新键，回车/应用后 config_set）
    hotkey_edit: String,
    long_hair: bool,
    dress: bool,
    colors: Value,
}

impl Default for St {
    fn default() -> Self {
        Self {
            status: "连接中…".into(),
            pet_state: "-".into(),
            current: "-".into(),
            scheme: 0,
            scale: 1.0,
            anim_speed: 1.0,
            auto_roam: true,
            autonomy: false,
            gravity: false,
            follow: true,
            sound: false,
            click_through: false,
            always_on_top: true,
            auto_run: false,
            managed: false,
            hotkey: "-".into(),
            hotkey_edit: String::new(),
            long_hair: false,
            dress: false,
            colors: Value::Null,
        }
    }
}

/// egui 默认字体不含中文，从系统里借一个（控制台与对话窗共用）
pub(crate) fn install_cjk_font(ctx: &egui::Context) {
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

/// 读线程单步：带帽读一行并解析为 JSON（BUG-20261226-034：服务端→控制台
/// 方向同受单行帽约束，不再无界积累）。`Some(v)` = 合法消息；超帽行 / 非
/// JSON 行跳过、连接保活（下一条状态推送自愈）；`None` = 对端关闭或读错误。
fn read_console_message(reader: &mut BufReader<TcpStream>, line: &mut String) -> Option<Value> {
    loop {
        line.clear();
        match crate::server::read_line_capped(reader, line) {
            crate::server::ReadLine::Eof | crate::server::ReadLine::TimedOut => return None,
            crate::server::ReadLine::Overflow => continue,
            crate::server::ReadLine::Line => {}
        }
        match serde_json::from_str(line.trim()) {
            Ok(v) => return Some(v),
            Err(_) => continue,
        }
    }
}

/// 控制台进程入口：连上桌宠服务后打开窗口（阻塞本进程）
pub fn run_client(addr: String) {
    let stream = loop {
        match TcpStream::connect(&addr) {
            Ok(s) => break s,
            Err(_) => std::thread::sleep(Duration::from_millis(300)),
        }
    };
    let _ = stream.set_nodelay(true);
    // 握手：声明自己是控制台进程（断线时桌宠据此决定是否重拉控制台）
    {
        let mut w = stream.try_clone().expect("clone stream");
        let _ = w.write_all(b"{\"hello\":\"console\"}\n");
    }

    let (tx, rx) = mpsc::channel::<Msg>();
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    std::thread::Builder::new()
        .name("console-reader".into())
        .spawn(move || {
            let mut line = String::new();
            while let Some(v) = read_console_message(&mut reader, &mut line) {
                let mut is_show = false;
                if v.get("event") == Some(&Value::String("show".into())) {
                    is_show = true;
                    eprintln!("[console-reader] 收到 show 事件");
                    let _ = tx.send(Msg::Show);
                } else if v.get("event") == Some(&Value::String("quit".into())) {
                    eprintln!("[console-reader] 收到 quit 事件");
                    let _ = tx.send(Msg::Quit);
                } else if let Some(st) = v.get("state") {
                    let _ = tx.send(Msg::State(st.clone()));
                } else {
                    continue;
                }
                // 关键：窗口隐藏时 egui 的 update 循环会挂起，
                // 必须从读线程跨线程唤醒它，Msg 才会被处理
                if let Some(c) = EGUI_CTX.get() {
                    if is_show {
                        c.send_viewport_cmd(ViewportCommand::Visible(true));
                    }
                    c.request_repaint();
                }
            }
            let _ = tx.send(Msg::Disconnected);
            eprintln!("[console-reader] 连接断开，已发 Disconnected");
            // 桌宠退出时同样要唤醒挂起的 UI，让它走"离线关闭"流程
            if let Some(c) = EGUI_CTX.get() {
                c.request_repaint();
            }
        })
        .expect("启动读线程失败");

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("桌宠控制台")
            .with_inner_size([440.0, 600.0])
            .with_always_on_top(),
        event_loop_builder: Some(Box::new(|builder| {
            #[cfg(target_os = "windows")]
            {
                use winit::platform::windows::EventLoopBuilderExtWindows;
                builder.with_any_thread(true);
            }
        })),
        ..Default::default()
    };
    if let Err(e) = eframe::run_native(
        "pet-console",
        options,
        Box::new(move |cc| {
            install_cjk_font(&cc.egui_ctx);
            let _ = EGUI_CTX.set(cc.egui_ctx.clone());
            Ok(Box::new(ConsoleApp {
                writer: stream,
                rx,
                st: St::default(),
                input: String::new(),
                tab: 0,
                last_scheme: 0,
                visible: true,
                connected: true,
                auto_hide: true,
                shown_at: -10.0,
                focused_since_show: true,
                poll_t: 0.0,
                hold_until: 0.0,
                now_t: 0.0,
                offline_since: None,
            }))
        }),
    ) {
        eprintln!("[console] eframe 失败: {e:?}");
    }
}

struct ConsoleApp {
    writer: TcpStream,
    rx: Receiver<Msg>,
    st: St,
    input: String,
    tab: usize,
    last_scheme: usize,
    visible: bool,
    connected: bool,
    auto_hide: bool,
    shown_at: f32,            // 最近一次显示的时刻（失焦隐藏的宽限期）
    focused_since_show: bool, // 显示后是否获得过焦点（没被点过就不触发失焦隐藏）
    poll_t: f32,
    hold_until: f32,
    now_t: f32,
    /// 检测到断线的真实时刻（墙上时钟；egui 的 stable_dt 在低帧率下被平滑截断，
    /// 累计 1.5 要 ~15 真实秒——不能用）
    offline_since: Option<Instant>,
}

impl ConsoleApp {
    fn hide(&mut self, ctx: &egui::Context) {
        if !self.visible {
            return;
        }
        self.visible = false;
        // 移出屏幕而非 Visible(false)：隐藏窗口会挂起 egui 循环，导致再也唤不醒
        ctx.send_viewport_cmd(ViewportCommand::OuterPosition(egui::pos2(
            -31000.0, -31000.0,
        )));
    }

    fn send(&mut self, line: &str) {
        let _ = self.writer.write_all(line.as_bytes());
        let _ = self.writer.write_all(b"\n");
    }
    fn cmd(&mut self, action: &str) {
        self.send(&json_str(action));
    }
    fn config_set(&mut self, key: &str, value: Value) {
        let line = serde_json::json!({"action": "config_set", "key": key, "value": value});
        self.send(&line.to_string());
        self.hold_until = self.now_t + 0.35;
    }
    fn say_text(&mut self, text: &str) {
        let line = serde_json::json!({"action": "say", "text": text, "dur_ms": 2200.0});
        self.send(&line.to_string());
    }
}

fn json_str(action: &str) -> String {
    serde_json::json!({"action": action}).to_string()
}

impl eframe::App for ConsoleApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.now_t += ctx.input(|i| i.stable_dt);

        // 服务端消息
        loop {
            match self.rx.try_recv() {
                Ok(Msg::State(v)) => {
                    self.connected = true;
                    if self.now_t >= self.hold_until {
                        self.apply_state(&v);
                    }
                }
                Ok(Msg::Show) => {
                    eprintln!("[console] 处理 show -> 移回屏幕");
                    self.visible = true;
                    self.shown_at = self.now_t;
                    self.focused_since_show = false; // 等用户点过它才算"被看过"
                    ctx.send_viewport_cmd(ViewportCommand::OuterPosition(egui::pos2(180.0, 120.0)));
                }
                Ok(Msg::Quit) => {
                    // 桌宠主动退出：立即跟随退出，不留幽灵进程
                    std::process::exit(0);
                }
                Ok(Msg::Disconnected) => {
                    self.connected = false;
                    eprintln!("[console] 处理 Disconnected visible={}", self.visible);
                    self.offline_since = Some(Instant::now());
                    if !self.visible {
                        // 隐藏（移出屏幕）时重绘定时链会被系统节流掐断，等不到宽限期，
                        // 直接退场；可见时走下面的宽限流程让用户看到"即将关闭"
                        std::process::exit(0);
                    }
                }
                Err(_) => break,
            }
        }

        // 周期拉取状态
        self.poll_t -= ctx.input(|i| i.stable_dt);
        if self.poll_t <= 0.0 {
            self.poll_t = 0.3;
            if self.connected {
                self.send("{\"action\":\"state\"}");
            }
        }

        // X 按钮/系统关闭：一律否决，改为移出屏幕（不真正隐藏窗口 —— 隐藏会让 egui 循环挂起）。
        // 真正的退出只走离线自退 / quit 事件的 process::exit
        if ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.hide(ctx);
        }
        // 失焦自动隐藏：仅当显示后真正获得过焦点又失去时才触发
        let focused = ctx.input(|i| i.viewport().focused.unwrap_or(true));
        if focused {
            self.focused_since_show = true;
        }
        if self.visible
            && self.auto_hide
            && self.now_t > 1.5
            && self.now_t - self.shown_at > 0.8
            && self.focused_since_show
            && !focused
        {
            self.hide(ctx);
        }
        ctx.request_repaint_after(Duration::from_millis(120));

        // 离线自退：必须放在可见性检查之前。用 process::exit 而非 ViewportCommand::Close——
        // 实测后者在 eframe 0.32 只推送通知事件、不真正关窗（"桌宠退了进程还在"实录）。
        // 可见时留 1.5s 宽限展示"即将关闭"提示
        if self.connected {
            self.offline_since = None;
        } else if let Some(t0) = self.offline_since {
            if t0.elapsed() > Duration::from_millis(1500) {
                eprintln!("[console] 离线超 1.5s，退出");
                std::process::exit(0);
            }
        }

        if !self.visible {
            return;
        }

        if !self.connected {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.label("桌宠已离线，控制台即将关闭…");
            });
            return;
        }

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("🧊 方块桌宠控制台").strong().size(16.0));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("退出桌宠").clicked() {
                        self.cmd("quit");
                        ctx.send_viewport_cmd(ViewportCommand::Close);
                    }
                    if ui.checkbox(&mut self.auto_hide, "失焦隐藏").changed() {
                        ctx.send_viewport_cmd(ViewportCommand::Focus);
                    }
                });
            });
            ui.separator();

            ui.horizontal(|ui| {
                ui.label("状态:");
                ui.label(egui::RichText::new(&self.st.status).weak());
                ui.separator();
                ui.label("动作:");
                ui.label(egui::RichText::new(&self.st.current).weak());
            });
            ui.separator();

            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.tab, 0, "状态");
                ui.selectable_value(&mut self.tab, 1, "外观与行为");
                ui.selectable_value(&mut self.tab, 2, "输入");
            });
            ui.separator();

            match self.tab {
                0 => self.status_ui(ui),
                1 => self.settings_ui(ui),
                _ => self.input_ui(ctx, ui),
            }
        });
    }
}

impl ConsoleApp {
    fn apply_state(&mut self, v: &Value) {
        if let Some(s) = v.get("status").and_then(|x| x.as_str()) {
            self.st.status = s.into();
        }
        if let Some(s) = v.get("pet_state").and_then(|x| x.as_str()) {
            self.st.pet_state = s.into();
        }
        if let Some(s) = v.get("current").and_then(|x| x.as_str()) {
            self.st.current = s.into();
        }
        if let Some(i) = v.get("scheme").and_then(|x| x.as_u64()) {
            self.st.scheme = i as usize;
        }
        if let Some(f) = v.get("scale").and_then(|x| x.as_f64()) {
            self.st.scale = f as f32;
        }
        if let Some(f) = v.get("anim_speed").and_then(|x| x.as_f64()) {
            self.st.anim_speed = f as f32;
        }
        for (k, field) in [
            ("auto_roam", 0usize),
            ("gravity", 1),
            ("follow", 2),
            ("long_hair", 3),
            ("dress", 4),
            ("autonomy", 5),
            ("sound", 6),
            ("click_through", 7),
            ("always_on_top", 8),
            ("auto_run", 9),
            ("managed", 10),
        ] {
            if let Some(b) = v.get(k).and_then(|x| x.as_bool()) {
                match field {
                    0 => self.st.auto_roam = b,
                    1 => self.st.gravity = b,
                    2 => self.st.follow = b,
                    3 => self.st.long_hair = b,
                    4 => self.st.dress = b,
                    5 => self.st.autonomy = b,
                    6 => self.st.sound = b,
                    7 => self.st.click_through = b,
                    8 => self.st.always_on_top = b,
                    9 => self.st.auto_run = b,
                    _ => self.st.managed = b,
                }
            }
        }
        if let Some(h) = v.get("hotkey") {
            if let Some(ok) = h.get("ok").and_then(|x| x.as_bool()) {
                self.st.hotkey = match (h.get("now").and_then(|x| x.as_str()), ok) {
                    (Some(k), true) => k.into(),
                    _ => "不可用".into(),
                };
            }
            // 编辑缓冲空时预填期望键（首次打开控制台可见当前配置）
            if let (Some(w), true) = (
                h.get("want").and_then(|x| x.as_str()),
                self.st.hotkey_edit.is_empty(),
            ) {
                self.st.hotkey_edit = w.into();
            }
        }
        if let Some(c) = v.get("colors") {
            self.st.colors = c.clone();
        }
    }

    fn status_ui(&mut self, ui: &mut egui::Ui) {
        egui::Grid::new("status")
            .num_columns(2)
            .spacing([12.0, 4.0])
            .show(ui, |ui| {
                ui.label("状态");
                ui.label(&self.st.pet_state);
                ui.end_row();
                ui.label("皮肤");
                ui.label(skins::all()[self.st.scheme.min(skins::all().len() - 1)].name);
                ui.end_row();
                ui.label("大小");
                ui.label(format!("{:.2} x", self.st.scale));
                ui.end_row();
            });
        ui.separator();
        ui.label(egui::RichText::new("快捷动作").strong());
        ui.horizontal_wrapped(|ui| {
            for (name, a) in [
                ("跳一跳", "jump"),
                ("打招呼", "wave"),
                ("点头", "nod"),
                ("摇头", "shake"),
            ] {
                if ui.button(name).clicked() {
                    self.cmd(a);
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            for (name, a) in [
                ("跳个舞", "dance"),
                ("转一圈", "spin"),
                ("睡觉", "sleep"),
                ("叫醒", "wake"),
                ("停止一切", "stop"),
            ] {
                if ui.button(name).clicked() {
                    self.cmd(a);
                }
            }
            // 办公带时长参数，不走单字段 cmd()
            if ui.button("坐下办公").clicked() {
                self.send(
                    &serde_json::json!({"action": "pose", "name": "work", "dur_ms": 25000.0})
                        .to_string(),
                );
                self.hold_until = self.now_t + 0.35;
            }
        });
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(
                "提示：拖拽移动，双击跳跃，滚轮缩放，右键菜单；桌面空白处的点击会穿透，不会挡住图标。",
            )
            .small()
            .weak(),
        );
    }

    fn settings_ui(&mut self, ui: &mut egui::Ui) {
        ui.label(egui::RichText::new("外观").strong());
        egui::Grid::new("look")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                ui.label("皮肤");
                ui.horizontal(|ui| {
                    for (i, s) in skins::all().iter().enumerate() {
                        if ui.selectable_label(self.st.scheme == i, s.name).clicked() {
                            self.last_scheme = i;
                            self.config_set("scheme", serde_json::json!(i));
                            self.st.scheme = i;
                        }
                    }
                });
                ui.end_row();

                ui.label("大小");
                let mut scale = self.st.scale;
                if ui
                    .add(egui::Slider::new(&mut scale, 0.6..=1.6).text("x"))
                    .changed()
                {
                    self.st.scale = scale;
                    self.config_set("scale", serde_json::json!(scale));
                }
                ui.end_row();

                ui.label("动画速度");
                let mut speed = self.st.anim_speed;
                if ui
                    .add(egui::Slider::new(&mut speed, 0.25..=3.0).text("x"))
                    .changed()
                {
                    self.st.anim_speed = speed;
                    self.config_set("anim_speed", serde_json::json!(speed));
                }
                ui.end_row();
            });

        // 部件颜色（五部位，#RRGGBB）
        ui.horizontal(|ui| {
            ui.label("颜色");
            let colors = self.st.colors.clone();
            let pick = |part: &str| -> [u8; 3] {
                colors
                    .get(part)
                    .and_then(|c| c.as_array())
                    .and_then(|a| {
                        Some([
                            (a.first()?.as_f64()? * 255.0) as u8,
                            (a.get(1)?.as_f64()? * 255.0) as u8,
                            (a.get(2)?.as_f64()? * 255.0) as u8,
                        ])
                    })
                    .unwrap_or([200, 200, 200])
            };
            let mut pending: Vec<(&str, String)> = Vec::new();
            for (label, part) in [
                ("肤色", "skin"),
                ("头发", "hair"),
                ("上衣", "shirt"),
                ("裤子", "pants"),
                ("鞋", "shoes"),
                ("眼睛", "eye"),
            ] {
                let mut arr = pick(part);
                if ui.color_edit_button_srgb(&mut arr).changed() {
                    pending.push((part, format!("#{:02x}{:02x}{:02x}", arr[0], arr[1], arr[2])));
                }
                ui.label(label);
            }
            for (part, hex) in pending {
                self.config_set(&format!("color.{part}"), serde_json::json!(hex));
            }
            if ui.small_button("还原").clicked() {
                let i = self.st.scheme;
                self.config_set("scheme", serde_json::json!(i));
            }
        });
        ui.separator();

        ui.label(egui::RichText::new("行为").strong());
        if ui
            .checkbox(
                &mut self.st.autonomy,
                "AI 自主模式（LLM 放养：自己散步/做动作/打盹，AI 可随时召回）",
            )
            .changed()
        {
            let v = self.st.autonomy;
            self.config_set("autonomy", serde_json::json!(v));
        }
        if ui
            .checkbox(
                &mut self.st.auto_roam,
                "本地闲逛（随机走动/犯困，与 AI 无关）",
            )
            .changed()
        {
            let v = self.st.auto_roam;
            self.config_set("auto_roam", serde_json::json!(v));
        }
        if ui
            .checkbox(&mut self.st.gravity, "重力下落（松手后掉到屏幕底部）")
            .changed()
        {
            let v = self.st.gravity;
            self.config_set("gravity", serde_json::json!(v));
        }
        if ui.checkbox(&mut self.st.follow, "眼神跟随鼠标").changed() {
            let v = self.st.follow;
            self.config_set("follow", serde_json::json!(v));
        }
        if ui
            .checkbox(
                &mut self.st.sound,
                "音效（跳舞鼓点+跳跃/放下提示音，默认关）",
            )
            .changed()
        {
            let v = self.st.sound;
            self.config_set("sound", serde_json::json!(v));
        }
        // 托管形态桌宠随网关启停，开机自启没有意义：复选框置灰并提示
        let mut auto_run_changed = false;
        ui.add_enabled_ui(!self.st.managed, |ui| {
            auto_run_changed = ui
                .checkbox(
                    &mut self.st.auto_run,
                    "开机自启（当前用户，登录后自动出现）",
                )
                .changed();
        });
        if self.st.managed {
            ui.label("托管形态随网关启停，不设开机自启");
        } else if auto_run_changed {
            let v = self.st.auto_run;
            self.config_set("auto_run", serde_json::json!(v));
        }
        if ui
            .checkbox(
                &mut self.st.click_through,
                "全局穿透（点击全落桌面，桌宠零捕获）",
            )
            .changed()
        {
            let v = self.st.click_through;
            self.config_set("click_through", serde_json::json!(v));
        }
        if ui
            .checkbox(
                &mut self.st.always_on_top,
                "总在最前（桌宠浮在其他窗口上方）",
            )
            .changed()
        {
            let v = self.st.always_on_top;
            self.config_set("always_on_top", serde_json::json!(v));
        }
        ui.horizontal(|ui| {
            ui.label("控制台热键");
            let resp = ui.text_edit_singleline(&mut self.st.hotkey_edit);
            let apply = ui.small_button("应用").clicked()
                || (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
            if apply && !self.st.hotkey_edit.trim().is_empty() {
                let k = self.st.hotkey_edit.trim().to_string();
                self.config_set("console_hotkey", serde_json::json!(k));
            }
            ui.label(format!("生效：{}", self.st.hotkey));
        });
        if ui.checkbox(&mut self.st.long_hair, "长发").changed() {
            let v = self.st.long_hair;
            self.config_set("long_hair", serde_json::json!(v));
        }
        if ui.checkbox(&mut self.st.dress, "裙装").changed() {
            let v = self.st.dress;
            self.config_set("dress", serde_json::json!(v));
        }
    }

    fn input_ui(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        ui.label(egui::RichText::new("说话 / 命令").strong());
        ui.label(
            egui::RichText::new("输入普通文字让桌宠说出来（头顶冒气泡，嘴巴会动）；\n以 { 开头则作为引擎 JSON 命令直接执行，例如：\n{\"action\":\"define\",\"name\":\"转圈跳舞\",\"steps\":[{\"action\":\"pose\",\"name\":\"spin\",\"dur_ms\":900},{\"action\":\"say\",\"text\":\"晕了~\"}]}\n定义后即可用 {\"action\":\"转圈跳舞\"} 调用。")
                .small()
                .weak(),
        );
        let send_btn = ui.button("发送").clicked();
        let resp = ui.add(
            egui::TextEdit::singleline(&mut self.input)
                .hint_text("你好呀～ 或 {\"action\":\"jump\"}")
                .desired_width(f32::INFINITY)
                .code_editor(),
        );
        let enter = resp.lost_focus() && ctx.input(|i| i.key_pressed(egui::Key::Enter));
        let do_submit = (send_btn || enter) && !self.input.trim().is_empty();
        let text = if do_submit {
            std::mem::take(&mut self.input)
        } else {
            String::new()
        };
        resp.request_focus();
        if !text.is_empty() {
            let t = text.trim().to_string();
            if t.starts_with('{') {
                self.send(&t); // 原样作为引擎 JSON 命令
            } else {
                self.say_text(&t);
            }
        }
    }
}

// ---------------- 测试 ----------------

#[cfg(test)]
mod tests;
