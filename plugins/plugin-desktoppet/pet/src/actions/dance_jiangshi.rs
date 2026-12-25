//! 僵尸蹦跳舞编舞乐句表 + 篝火道具（Jiangshi 舞风的全部事实）。

use super::{dance_phases, sk, DanceStyle, StepKey};
use crate::model::{BoxDef, Pose, TriJ};
use crate::skins::SkinDef;
use glam::{Mat4, Vec3};

// —— 僵尸单乐句（133 BPM 锣鼓点，双臂前伸蹦跳）——
// 关节表只负责"手臂前伸姿态 + 微幅摆头"；蹦跳的高度/朝向由 root_jiangshi
// 按拍相位与绕圈角算（root 级运动不进 StepKey）。其他皮肤选 jiangshi 风格
// 也能跳这套前伸小跳（无绕圈）；僵尸皮肤 joints 再被 jiangshi_cover 统一。
pub(crate) const BARS_JIANGSHI: [&[StepKey; 9]; 4] = [
    &[
        sk(
            -0.25, 0.25, -1.5, -1.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.00, 0.05, 0.0,
        ),
        sk(
            -0.25, 0.25, -1.5, -1.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.12, 0.05, 0.10,
        ),
        sk(
            -0.25, 0.25, -1.55, -1.45, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.00, 0.05, 0.0,
        ),
        sk(
            -0.25, 0.25, -1.5, -1.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, -0.12, 0.05, -0.10,
        ),
        sk(
            -0.25, 0.25, -1.5, -1.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.00, 0.05, 0.0,
        ),
        sk(
            -0.25, 0.25, -1.45, -1.55, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.12, 0.05, 0.10,
        ),
        sk(
            -0.25, 0.25, -1.5, -1.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.00, 0.05, 0.0,
        ),
        sk(
            -0.25, 0.25, -1.5, -1.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, -0.12, 0.05, -0.10,
        ),
        sk(
            -0.25, 0.25, -1.5, -1.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.00, 0.05, 0.0,
        ), // 回环
    ],
    &[sk(
        -0.25, 0.25, -1.5, -1.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.00, 0.05, 0.0,
    ); 9], // 后三乐句同循环（32 拍大循环对齐用）
    &[sk(
        -0.25, 0.25, -1.5, -1.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.00, 0.05, 0.0,
    ); 9],
    &[sk(
        -0.25, 0.25, -1.5, -1.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.00, 0.05, 0.0,
    ); 9],
];

/// 篝火道具（僵尸皮肤跳舞无条件 / 其他皮肤选 jiangshi 风格的舞会彩蛋）：
/// 石头圈 + 交叉木柴 + 双层火焰三角（明暗闪动，照擎天喷焰 flick）。
/// 独立 root T(0,0,0)（与绕圈椭圆同心，不吃人物 bob；椭圆中心=原点，
/// 僵尸进场从火心滑出 = "火堆中起舞"）；火焰 pts 直接写篝火局部坐标
/// （m 用 IDENTITY，不加 hover——跑车第三坑教训）。alpha 跟舞的进出场
/// 包络 w，退场随僵尸一起淡出。
pub(crate) fn build_bonfire(p: &Pose, skin: &SkinDef) -> (Vec<BoxDef>, Vec<TriJ>, Mat4) {
    let (mut boxes, mut tris) = (Vec::new(), Vec::new());
    // 任何舞风都出篝火是僵尸皮肤标志（bonfire_always）；其他皮肤仅选
    // Jiangshi 舞风时共享篝火舞会彩蛋
    if p.dance == 0.0 || (p.dance_style != DanceStyle::Jiangshi && !skin.bonfire_always) {
        return (boxes, tris, Mat4::IDENTITY);
    }
    let (w, _, _, _) = dance_phases(p.dance, p.dance_style, p.dance_beat);
    if w < 0.01 {
        return (boxes, tris, Mat4::IDENTITY);
    }
    let t = p.t;
    let fire = [1.00, 0.45, 0.10]; // 外焰橙
    let fire_in = [1.00, 0.80, 0.25]; // 内焰黄
    let stone = [0.42, 0.43, 0.45];
    let wood = [0.38, 0.26, 0.15];
    // 石头圈：6 块小灰石围成半径 1.4 的圈（pivot 携带位置、yaw 自转拼接地）
    for i in 0..6 {
        let a = i as f32 * std::f32::consts::TAU / 6.0;
        boxes.push(BoxDef {
            pivot: Vec3::new(1.4 * a.cos(), 0.35, 1.4 * a.sin()),
            offset: Vec3::ZERO,
            half: Vec3::new(0.55, 0.35, 0.45),
            yaw: a,
            pitch: 0.0,
            roll: 0.0,
            col: stone,
            a: w,
        });
    }
    // 交叉木柴：4 根穿中心交错搭（不同高度错落）
    for (i, (yaw, y)) in [(0.0f32, 0.85f32), (0.8, 1.1), (1.6, 0.85), (2.4, 1.1)]
        .iter()
        .enumerate()
    {
        let _ = i;
        boxes.push(BoxDef {
            pivot: Vec3::new(0.0, *y, 0.0),
            offset: Vec3::ZERO,
            half: Vec3::new(0.26, 0.22, 1.3),
            yaw: *yaw,
            pitch: 0.0,
            roll: 0.0,
            col: wood,
            a: w,
        });
    }
    // 火焰：4 舌外焰（橙，随 flick 变高变透）+ 内焰（黄）+ 中央主焰
    for i in 0..5 {
        let (px, pz, base) = if i < 4 {
            let a = i as f32 * std::f32::consts::TAU / 4.0 + 0.79;
            (0.85 * a.cos(), 0.85 * a.sin(), 1.0f32)
        } else {
            (0.0, 0.0, 1.2f32) // 中央主焰底座更高
        };
        let flick = 0.5 + 0.5 * (t * 13.0 + i as f32 * 1.7).sin();
        let h = base * (2.0 + 1.4 * flick);
        tris.push(TriJ {
            m: Mat4::IDENTITY,
            pts: [
                Vec3::new(px - 0.55, base, pz),
                Vec3::new(px + 0.55, base, pz),
                Vec3::new(px, base + h, pz),
            ],
            col: fire,
            a: w * (0.7 + 0.3 * flick),
        });
        let hi = base * (1.1 + 0.7 * flick);
        tris.push(TriJ {
            m: Mat4::IDENTITY,
            pts: [
                Vec3::new(px - 0.28, base, pz),
                Vec3::new(px + 0.28, base, pz),
                Vec3::new(px, base + hi, pz),
            ],
            col: fire_in,
            a: w,
        });
    }
    // root = 均匀缩 0.8：大圈（半轴 7.2/7.5）后人贴火圈蹦，火堆同步缩一号
    // 防袖口/身体穿进大火舌；几何定义不变，只缩 root
    (boxes, tris, Mat4::from_scale(Vec3::splat(0.8)))
}
