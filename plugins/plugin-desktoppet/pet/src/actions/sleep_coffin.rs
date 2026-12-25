//! 棺材睡眠特效（特效二）：故事线相位包 + 根矩阵 + 棺材道具。

use crate::model::{BoxDef, Pose, TriJ};
use glam::{Mat4, Vec3};

/// 棺材睡眠特效（特效二）故事线时间轴（秒，et = |sleep_phase| 入场秒数）——
/// 按用户手绘草图（gc.0/1/2）重定：①跳起(0..1.05)→②棺材滑入(0.2..0.95，
/// 盖板整组搁在右端=开着口滑入)→③侧身坐进头端敞口+转身90°(1.05..1.65，
/// 只露头+帽，前伸臂搭在右沿上；1.65..2.30 静坐呼吸拍)→④平滑躺下(2.30..2.95
/// 绕脚底 Rz 90°，脸朝天、双臂随身体指向天)→⑤盖板从右滑回合棺(2.95..3.65)。
/// 退场 = 同函数倒放（sleep_phase 递减，model 取 abs）。
pub const CX_ALL: f32 = 3.65;

/// 棺材故事线相位包（root_coffin 与 build_coffin 共用唯一事实来源）。
pub(crate) struct CoffinFx {
    /// 跳起高度（u）
    pub(crate) hop: f32,
    /// 空中横移（脚位 x，u）：坐姿 −4（坐进头端敞口，臂端 −4+13.55×0.68=5.2
    /// 搭在右沿 5.3 上、盖板停靠左缘 6.2 净空 1.0），躺平随身体展开右滑到
    /// 9.9（头端帽珠 9.9−34.7×0.58=−10.2 收进头端墙内 −11.4）
    pub(crate) shift: f32,
    /// 棺材滑入+淡入 0..1
    pub(crate) arrive: f32,
    /// 坐平 0..1（下压沉坐 8.43：帽顶 15.2 露出沿、肩下全藏棺内）
    pub(crate) sit: f32,
    /// 侧身转向 0..1（坐下同时 Ry 90° 面朝 +x——"侧身坐到棺材里"）
    pub(crate) turn: f32,
    /// 躺平 0..1（身体绕脚底 Rz 90°，脸朝天；同时 root 从 −8.43 升回 −1.4）
    pub(crate) lie: f32,
    /// 盖板从右滑回合棺 0..1（lid_x = 18·(1−close)）
    pub(crate) close: f32,
    /// 入棺缩放（跳起缩到 0.68；躺平再收 0.58——帽顶珠 34.7×0.58=20.1，
    /// 9.9−20.1=−10.2 收进头端墙 −11.4，帽子全进棺）
    pub(crate) scale: f32,
}

pub(crate) fn coffin_phases(et: f32) -> CoffinFx {
    let ss = |a: f32, b: f32| {
        let u = ((et - a) / (b - a)).clamp(0.0, 1.0);
        u * u * (3.0 - 2.0 * u)
    };
    let hop = if et < 1.05 {
        4.5 * (std::f32::consts::PI * (et / 1.05).clamp(0.0, 1.0)).sin()
    } else {
        0.0
    };
    let lie = ss(2.30, 2.95);
    CoffinFx {
        hop,
        shift: -4.0 * ss(1.05, 1.55) + 13.9 * lie, // 坐进头端（−4），躺平展身右滑 9.9
        arrive: ss(0.20, 0.95),                    // 棺先到位，人再落（椅子先例）
        sit: ss(1.05, 1.65),
        turn: ss(1.05, 1.55), // 坐下前半程完成侧身
        lie,
        close: ss(2.95, CX_ALL), // 盖板滑回合棺（1.65..2.30 静坐拍）
        scale: 1.0 - 0.32 * ss(0.0, 0.60) - 0.10 * lie,
    }
}

/// 躺棺睡眠根矩阵（特效二，按草图重定）：跳起→棺材滑入→侧身坐进头端
/// 敞口（Ry 90° 面朝 +x，深坐 8.43 只露头+帽，前伸臂搭右沿）→平滑
/// 躺平（Rz 90° 绕脚底，脸朝天、双臂指向天，root 同时升回 −1.4）→
/// 盖板从右滑回合棺。相位唯一来源 coffin_phases（与棺材道具共用）；
/// 唤醒退场 = sleep_phase 递减倒放同一条曲线，落点回原位站立无闪跳。
/// 经 SLEEP_FX 注册表（root 字段）由 sleep_root 分发。
pub(crate) fn root_coffin(p: &Pose) -> Mat4 {
    let fx = coffin_phases(p.sleep_phase.abs());
    let lie_rot = std::f32::consts::FRAC_PI_2 * fx.lie;
    let sit_yaw = std::f32::consts::FRAC_PI_2 * fx.turn;
    // 坐棺 = 直腿深坐（僵尸关节不弯的人设：腿 pitch/knee 恒 0）。沉坐
    // 8.43：帽顶珠顶 15.2 露出棺沿（草图 1：只露头+帽）、肩下全藏棺内，
    // 脚 −9.7 深沉被棺底+前壁+窗口底三重遮挡；前伸臂（世界 x 达 5.2、
    // y 5.2..6.1）恰搭在右沿（沿高 5.3）上——草图坐姿。
    // 躺平：Rz 满角后各件世界 y = root + scale·局部 z——root 由 −8.43
    // 升回 −1.4（+7.03·lie），臂尖朝天 6.49 全在盖板板厚带（贴沿
    // 6.0..7.8 随沿斜）内，合盖滑过时被板厚整个含住不穿帮；沉底件
    // （背/花翎/辫子 −4.0..−6.0）被前壁+台座+窗口底遮挡，出不了剪影。
    // 矩阵序 Rz·Ry：Rz 绕世界 z（观众轴）——侧身（Ry 面朝 +x）躺平后
    // 头朝 −x 棺头端、脸朝天朝观众；Rz 绕局部脚底原点，转时脚位不动。
    let drop = 8.43 * fx.sit; // 深坐基底（lie 升起时仍保留基底，勿乘 (1−lie)）
    let rise = 7.03 * fx.lie;
    let bob = 0.22 * (p.t * 1.6).sin() * fx.scale;
    Mat4::from_translation(Vec3::new(fx.shift, fx.hop - drop + rise + bob, 0.0))
        * Mat4::from_rotation_z(lie_rot)
        * Mat4::from_rotation_y(sit_yaw)
        * Mat4::from_scale(Vec3::splat(fx.scale))
}

/// 棺材道具（僵尸睡眠特效二）：按用户手绘草图重画（gc.0/1/2——黑=底座、
/// 红=盖板，仅标部件位置非配色）——梯形盆棺身：四壁外撇、顶口是一条从
/// 左（头端高）到右（脚端低）的连续斜沿；双板斜盖：下层长板底面贴沿 +
/// 上层楔形短板（更陡、左端合缝向右张口露缝），开盖 = 整组盖板滑到右端
/// 搁着（右半出窗=窗裁剪语义），露出左端棺口。配色仍红木系（用户钦定）。
/// 相位与 root_coffin 共用 coffin_phases；门控绑定皮肤（仅僵尸自带；
/// build() 处 sleep_fx!=0 才调用）。
pub(crate) fn build_coffin(p: &Pose) -> (Vec<BoxDef>, Vec<TriJ>, Mat4) {
    let (mut boxes, mut tris) = (Vec::new(), Vec::new());
    if p.sleep_fx == 0.0 || p.sleep_phase == 0.0 {
        return (boxes, tris, Mat4::IDENTITY);
    }
    let fx = coffin_phases(p.sleep_phase.abs());
    if fx.arrive < 0.01 {
        return (boxes, tris, Mat4::IDENTITY);
    }
    let wood = [0.56, 0.20, 0.13]; // 红木主色（正面 ×1.0 → 亮红棕）
    let wood_hi = [0.64, 0.26, 0.16]; // 红木亮面（顶 ×1.3 更亮，塑形微差）
    let wood_dk = [0.34, 0.11, 0.07]; // 深红棕（台座）
    let silk = [0.58, 0.13, 0.15]; // 亮红绒内衬
    let gold = [0.86, 0.70, 0.32]; // 盖板金线
    let a = fx.arrive;
    // 棺体从左侧滑入（照桌椅 arrive 先例）。全程开盖（盖板整组搁右端），
    // 滑入途中盖板从人物身前掠过——深度测试盖板 z4.0 近于人物 ±1.7，
    // 读作"棺材从僵尸前面滑入"（cf2 已验证的遮挡语义）
    let slide = -22.0 * (1.0 - a);
    // 盖板开合：close 0=全开搁右端(lid_x 18)、1=合盖居中——草图 0/1 全程
    // 开盖、合盖只在最后一拍；唤醒倒放先开盖再起身
    let lid_x = 18.0 * (1.0 - fx.close);
    // 棺口斜沿坡度：沿高沿 = 6.0 − 0.1316x（左端 −11.4 → 7.5，右端 +11.4 → 4.5）
    let rim_roll = -0.1316f32;
    let mut cbox = |x: f32, y: f32, z: f32, hx: f32, hy: f32, hz: f32, col: [f32; 3], roll: f32| {
        boxes.push(BoxDef {
            pivot: Vec3::new(x, y, z),
            offset: Vec3::ZERO,
            half: Vec3::new(hx, hy, hz),
            yaw: 0.0,
            pitch: 0.0,
            roll,
            col,
            a,
        });
    };
    // —— 棺身（草图黑件位置）：厚台座（接地，坐姿沉脚 −9.7 深于其覆盖带，
    //      由窗口底裁剪兜底）+ 底板 + 前后墙（上板顶边=斜沿；下补板同坡度
    //      填上板下缘与台座间的月牙缺口，同色接缝不可见）——
    cbox(0.0 + slide, -0.75, 0.0, 11.4, 1.3, 3.85, wood_dk, 0.0); // 厚台座
    cbox(0.0 + slide, 0.35, 0.0, 12.0, 0.35, 4.05, wood, 0.0); // 底板
    for s in [-1.0f32, 1.0] {
        cbox(
            0.0 + slide,
            4.0,
            s * 3.70,
            11.4,
            2.0,
            0.35,
            wood_hi,
            rim_roll,
        ); // 上板
        cbox(0.0 + slide, 1.7, s * 3.70, 11.4, 2.4, 0.35, wood, rim_roll); // 下补板
    }
    // 两端墙外撇（梯形盆）：roll 使顶边内倾、底边外张（左头端高 7.5、右脚端矮 4.5）
    cbox(-11.3 + slide, 3.75, 0.0, 0.35, 3.75, 3.70, wood_hi, -0.12);
    cbox(11.3 + slide, 2.25, 0.0, 0.35, 2.25, 3.45, wood, 0.12);
    cbox(0.0 + slide, 0.78, 0.0, 10.8, 0.06, 3.2, silk, 0.0); // 红绒内衬
                                                              // —— 双板斜盖（草图红件位置）：下长板底面贴斜沿（厚 1.8 板身含住
                                                              //      躺平朝天臂尖 6.49±0.78）、上楔板更陡（roll −0.22）底边全程
                                                              //      贴住/微沉入长板顶面（左端头对齐沉 0.17、向右渐沉 1.59，尖端
                                                              //      x≈−0.6 没入）——两板无缝一体楔形盖，禁浮空缝；金线各贴两板前脸 ——
    cbox(lid_x + slide, 6.9, 0.0, 11.8, 0.9, 4.0, wood_hi, rim_roll); // 下长板
    cbox(lid_x + slide - 3.8, 8.0, 0.0, 8.0, 0.6, 3.4, wood, -0.22); // 上楔板
    cbox(lid_x + slide, 6.6, 4.06, 11.0, 0.12, 0.06, gold, rim_roll); // 长板金线
    cbox(
        lid_x + slide - 3.8,
        8.22,
        3.46,
        7.3,
        0.12,
        0.06,
        gold,
        -0.22,
    ); // 楔板金线
    let _ = &mut tris;
    (boxes, tris, Mat4::IDENTITY)
}
