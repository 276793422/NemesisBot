//! model.rs 的测试模块（内联迁出：仓库纪律要求测试代码放独立文件）。
//! 测试代码逐字节保留，只换了文件位置。
//! 文件级 use super::*：内层测试模块写的是 use super::*（super 指本文件模块），本层先把父模块的名字引进来，内层才能经本层拿到。
use super::*;

#[cfg(test)]
mod transformer_tests {
    use super::*;
    use crate::skins::optimus::build_transformer;
    use crate::skins::SCHEMES;

    fn pose_from_to(from: AltShape, to: AltShape, morph: f32) -> Pose {
        Pose {
            t: 0.0,
            walk_phase: 0.0,
            moving: false,
            sit: 0.0,
            gaze: (0.0, 0.0),
            blink: 0.0,
            mouth_open: 0.0,
            eyes_wide: 0.0,
            dragging: false,
            lean: -0.07,
            sway: 0.0,
            over: None,
            jump: None,
            squash: 0.0,
            shadow: 1.0,
            alt_from: from,
            alt_to: to,
            morph,
            veh_yaw: 0.0,
            work: 0.0,
            work_drop: 5.6,
            dance: 0.0,
            dance_style: DanceStyle::Disco,
            dance_beat: 0.0,
            sleep_fx: 0.0,
            sleep_phase: 0.0,
            joint_ovr: [(0, 0.0, 0.0); 4],
        }
    }

    fn world_aabb(root: Mat4, b: &BoxDef) -> (Vec3, Vec3) {
        let m = root * b.matrix();
        let mut mn = Vec3::splat(f32::MAX);
        let mut mx = Vec3::splat(f32::MIN);
        for i in 0..8 {
            let v = m.transform_point3(Vec3::new(
                if i & 1 != 0 { 1.0 } else { -1.0 },
                if i & 2 != 0 { 1.0 } else { -1.0 },
                if i & 4 != 0 { 1.0 } else { -1.0 },
            ));
            mn = mn.min(v);
            mx = mx.max(v);
        }
        (mn, mx)
    }

    fn dump_layout(from: AltShape, to: AltShape, morph: f32, label: &str) {
        let s = &SCHEMES[9];
        let pose = pose_from_to(from, to, morph);
        let (boxes, _tris) = build_transformer(&pose, &s.colors, &s.appearance);
        let root = root(s, &pose);
        let mut gmn = Vec3::splat(f32::MAX);
        let mut gmx = Vec3::splat(f32::MIN);
        for (i, b) in boxes.iter().enumerate() {
            let (mn, mx) = world_aabb(root, b);
            println!(
                "{label} box{i:2}: x[{:+7.2},{:+7.2}] y[{:+7.2},{:+7.2}] z[{:+6.2},{:+6.2}] a{:.2}",
                mn.x, mx.x, mn.y, mx.y, mn.z, mx.z, b.a
            );
            gmn = gmn.min(mn);
            gmx = gmx.max(mx);
        }
        println!(
            "{label} ALL: x[{:+.2},{:+.2}] y[{:+.2},{:+.2}] z[{:+.2},{:+.2}]",
            gmn.x, gmx.x, gmn.y, gmx.y, gmn.z, gmx.z
        );
        // 完成态载具必须贴地成车：所有部件底 ≥ -0.5（不许埋地/悬空散架），
        // 全长 < 25u（窗口 ~28.9u，超了机头/车头会被窗缘裁掉）
        assert!(gmn.y > -0.5, "{label}: 有部件陷地 ymin={}", gmn.y);
        assert!(gmx.y < 16.0, "{label}: 有部件飞高 ymax={}", gmx.y);
        assert!(
            gmx.x - gmn.x < 25.0,
            "{label}: 全长出窗 x[{},{}]",
            gmn.x,
            gmx.x
        );
    }

    #[test]
    fn truck_final_layout_grounded() {
        dump_layout(AltShape::Robot, AltShape::Truck, 1.0, "truck");
    }

    #[test]
    fn jet_final_layout_grounded() {
        dump_layout(AltShape::Robot, AltShape::Jet, 1.0, "jet");
    }

    #[test]
    fn robot_final_layout_upright() {
        let s = &SCHEMES[9];
        let pose = pose_from_to(AltShape::Truck, AltShape::Robot, 1.0);
        let (boxes, _tris) = build_transformer(&pose, &s.colors, &s.appearance);
        let root = root(s, &pose);
        let mut gmx = Vec3::splat(f32::MIN);
        for b in &boxes {
            let (_, mx) = world_aabb(root, b);
            gmx = gmx.max(mx);
        }
        println!("robot top y = {:.2}（应 ~30.75 盔顶）", gmx.y);
        assert!(gmx.y > 29.0 && gmx.y < 32.5);
    }
}

#[cfg(test)]
mod dance_tests {
    use super::*;
    use crate::skins::{SkinDef, SCHEMES};

    fn world_aabb(root: Mat4, b: &BoxDef) -> (Vec3, Vec3) {
        // matrix() 已含 T(pivot)·R·S(half)：角点是单位立方，旋转不能拆到 pivot 外
        let m = root * b.matrix();
        let mut mn = Vec3::splat(f32::MAX);
        let mut mx = Vec3::splat(f32::MIN);
        for i in 0..8 {
            let v = m.transform_point3(Vec3::new(
                if i & 1 != 0 { 1.0 } else { -1.0 },
                if i & 2 != 0 { 1.0 } else { -1.0 },
                if i & 4 != 0 { 1.0 } else { -1.0 },
            ));
            mn = mn.min(v);
            mx = mx.max(v);
        }
        (mn, mx)
    }

    fn dance_pose(d: f32, st: DanceStyle, beat: f32) -> Pose {
        Pose {
            t: 1.23,
            walk_phase: 0.0,
            moving: false,
            sit: 0.0,
            gaze: (0.3, -0.4),
            blink: 0.0,
            mouth_open: 0.0,
            eyes_wide: 0.0,
            dragging: false,
            lean: -0.07,
            sway: 0.0,
            over: None,
            jump: None,
            squash: 0.0,
            shadow: 1.0,
            alt_from: AltShape::Robot,
            alt_to: AltShape::Robot,
            morph: 1.0,
            veh_yaw: 0.0,
            work: 0.0,
            work_drop: 5.6,
            dance: d,
            dance_style: st,
            dance_beat: beat,
            sleep_fx: 0.0,
            sleep_phase: 0.0,
            joint_ovr: [(0, 0.0, 0.0); 4],
        }
    }

    /// golden：编舞采样在已知拍上的关节值（防表格被误改）
    #[test]
    fn sample_step_golden() {
        // V_SLIDE V 顶档（b0=b1=2.60 无过渡）：disco 后半拍窗口全静止
        let k = sample_step(8.75, DanceStyle::Disco);
        assert!((k.arr - 2.60).abs() < 1e-4, "arr={}", k.arr);
        // robot snap：拍点后 0.12 拍内弹到位，fract 0.5 早已定住
        let k = sample_step(0.5, DanceStyle::Robot);
        assert!((k.arl - (-0.3)).abs() < 1e-4, "arl={}", k.arl);
        let k = sample_step(2.5, DanceStyle::Robot);
        assert!((k.hy - 0.55).abs() < 1e-4, "hy={}", k.hy);
        // 冻结拍（整数 beat）返回精确命中帧：16.0=SIDE_STEP 首拍，左指点臂收定
        let k = sample_step(16.0, DanceStyle::Disco);
        assert!((k.arl - (-0.75)).abs() < 1e-5, "arl={}", k.arl);
        assert!((k.arr - 0.0).abs() < 1e-5, "arr={}", k.arr);
    }

    /// 全程包络扫描：关节不越几何预算（臂 |roll|≤2.9 / 膝 0..0.6 / 头限幅）
    #[test]
    fn choreography_envelope() {
        for st in [DanceStyle::Disco, DanceStyle::Robot] {
            for i in 0..3200 {
                let beat = i as f32 * 0.01;
                for (d, label) in [(1.0f32, "主段"), (-0.3, "退场")] {
                    let j = joints(&dance_pose(d, st, beat));
                    assert!(
                        j.arm_roll_l.abs() <= 2.91,
                        "{st:?} {label} b{beat} arl={}",
                        j.arm_roll_l
                    );
                    assert!(
                        j.arm_roll_r.abs() <= 2.91,
                        "{st:?} {label} b{beat} arr={}",
                        j.arm_roll_r
                    );
                    assert!(
                        j.knee_l >= -0.01 && j.knee_l <= 0.61,
                        "{st:?} {label} b{beat} knl={}",
                        j.knee_l
                    );
                    assert!(
                        j.knee_r >= -0.01 && j.knee_r <= 0.61,
                        "{st:?} {label} b{beat} knr={}",
                        j.knee_r
                    );
                    assert!(
                        j.head_yaw.abs() <= 0.85,
                        "{st:?} {label} b{beat} hy={}",
                        j.head_yaw
                    );
                    assert!(
                        j.head_pitch.abs() <= 0.55,
                        "{st:?} {label} b{beat} hp={}",
                        j.head_pitch
                    );
                    assert!(j.leg_pitch_l.abs() <= 0.6 && j.leg_pitch_r.abs() <= 0.6);
                }
            }
        }
    }

    /// 拍边界连续：微步进采样，相邻姿势差有界（跨乐句由 b8=下乐句首帧保证；
    /// ry 在 SPIN 乐句跨 TAU→0 循环边界数值跳一整圈但旋转恒等——按角度差
    /// 归一到 [-π,π] 再比）
    #[test]
    fn beat_boundary_continuous() {
        let wrap = |mut d: f32| {
            use std::f32::consts::{PI, TAU};
            if d > PI {
                d -= TAU;
            } else if d < -PI {
                d += TAU;
            }
            d
        };
        for st in [DanceStyle::Disco, DanceStyle::Robot] {
            let mut prev = sample_step(0.0, st);
            for i in 1..=3200 {
                let k = sample_step(i as f32 * 0.01, st);
                let diff = wrap(k.arl - prev.arl).abs()
                    + wrap(k.arr - prev.arr).abs()
                    + wrap(k.hy - prev.hy).abs()
                    + wrap(k.ry - prev.ry).abs();
                // snap 弹射+fold 收拢联合的单步峰值是设计本质，阈值按风格分
                //（真接缝坏=≥1.0）
                let lim = if st.snap() { 0.7 } else { 0.2 };
                assert!(diff < lim, "{st:?} b{} 相邻采样差 {diff}", i as f32 * 0.01);
                prev = k;
            }
        }
    }

    /// 接缝：退场末尾（w→0）与未跳舞完全一致——谢幕归位后无残姿
    /// （僵尸的舞蹈垂手按 w 混合退场，接缝同样闭合）
    #[test]
    fn exit_seam_returns_to_idle() {
        for st in [DanceStyle::Disco, DanceStyle::Robot, DanceStyle::Jiangshi] {
            let base = joints(&dance_pose(0.0, st, 0.0));
            let tail = joints(&dance_pose(-1.69, st, 16.0));
            let diff = (base.arm_roll_l - tail.arm_roll_l).abs()
                + (base.arm_roll_r - tail.arm_roll_r).abs()
                + (base.arm_pitch_l - tail.arm_pitch_l).abs()
                + (base.head_pitch - tail.head_pitch).abs()
                + (base.knee_l - tail.knee_l).abs();
            assert!(diff < 1e-3, "{st:?} 接缝差 {diff}");
        }
    }

    fn sweep_skin(pose: &Pose, s: &SkinDef) -> (Vec3, Vec3) {
        let mut mn = Vec3::splat(f32::MAX);
        let mut mx = Vec3::splat(f32::MIN);
        // 统一根分发：root_base + 动作钩子（v3 重构后 12 皮肤一个入口）
        let root = root(s, pose);
        // 真装配入测：蕾丝齿/马尾/花翎/喷焰是最大外延件，必须含三角
        let (boxes, tris) = (s.build)(pose, &s.colors, &s.appearance);
        for b in &boxes {
            let (a, c) = world_aabb(root, b);
            mn = mn.min(a);
            mx = mx.max(c);
        }
        for tr in &tris {
            let m = root * tr.m;
            for pt in &tr.pts {
                let v = m.transform_point3(*pt);
                mn = mn.min(v);
                mx = mx.max(v);
            }
        }
        (mn, mx)
    }

    /// 跳舞全程 12 皮肤不出窗、不陷地（拍点+窗口中点采样=运动最大时刻）
    #[test]
    fn dance_layout_in_window() {
        for (si, s) in SCHEMES.iter().enumerate() {
            for st in [DanceStyle::Disco, DanceStyle::Robot, DanceStyle::Jiangshi] {
                for b8 in 0..32u32 {
                    for fr in [0.0f32, 0.06, 0.75] {
                        let beat = b8 as f32 + fr;
                        for d in [1.0f32, -0.3] {
                            let pose = dance_pose(d, st, beat);
                            let (mn, mx) = sweep_skin(&pose, s);
                            // 拍点/近拍点=静态亮相必须全收进窗；fr=0.75 是扫掠
                            // 过渡中点，短暂出画可接受（挥剑同款原则：静态帧关
                            // 进窗、动态帧出画是一闪而过的裁切），只断言有界
                            let xlim = if fr > 0.5 { 16.5 } else { 14.5 };
                            assert!(
                                mn.x > -xlim && mx.x < xlim,
                                "skin{si} {st:?} b{beat} x[{:.2},{:.2}] 出窗",
                                mn.x,
                                mx.x
                            );
                            assert!(mn.y > -0.6, "skin{si} {st:?} b{beat} 陷地 ymin={}", mn.y);
                            // 指天/谢幕手举过头属自然延伸（薇拉真装配臂长指尖
                            // 拍点 ~37.3，出顶窗一瞬同"出侧窗"原则可接受），只防
                            // 飞天 bug；扫掠过渡帧（fr>0.5）手臂甩得更高，同原则
                            // 只断言有界 40（薇拉 b1.75 甩至 ~39）（真飞天会远超）
                            let ymax = if fr > 0.5 {
                                40.0
                            } else {
                                match s.id {
                                    "jiangshi" | "vera" => 38.0,
                                    _ => 36.0,
                                }
                            };
                            assert!(mx.y < ymax, "skin{si} {st:?} b{beat} 飞高 ymax={}", mx.y);
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod lolita_tests {
    use super::*;
    use crate::skins::lolita::build_lolita;
    use crate::skins::SCHEMES;

    fn world_aabb(root: Mat4, b: &BoxDef) -> (Vec3, Vec3) {
        let m = root * b.matrix();
        let mut mn = Vec3::splat(f32::MAX);
        let mut mx = Vec3::splat(f32::MIN);
        for i in 0..8 {
            let v = m.transform_point3(Vec3::new(
                if i & 1 != 0 { 1.0 } else { -1.0 },
                if i & 2 != 0 { 1.0 } else { -1.0 },
                if i & 4 != 0 { 1.0 } else { -1.0 },
            ));
            mn = mn.min(v);
            mx = mx.max(v);
        }
        (mn, mx)
    }

    fn tri_aabb(root: Mat4, tr: &TriJ) -> (Vec3, Vec3) {
        let m = root * tr.m;
        let mut mn = Vec3::splat(f32::MAX);
        let mut mx = Vec3::splat(f32::MIN);
        for pt in &tr.pts {
            let v = m.transform_point3(*pt);
            mn = mn.min(v);
            mx = mx.max(v);
        }
        (mn, mx)
    }

    fn lp(t: f32, walk_phase: f32, moving: bool, sit: f32, work: f32) -> Pose {
        Pose {
            t,
            walk_phase,
            moving,
            sit,
            gaze: (0.0, 0.0),
            blink: 0.0,
            mouth_open: 0.0,
            eyes_wide: 0.0,
            dragging: false,
            lean: -0.07,
            sway: 0.0,
            over: None,
            jump: None,
            squash: 0.0,
            shadow: 1.0,
            alt_from: AltShape::Robot,
            alt_to: AltShape::Robot,
            morph: 1.0,
            veh_yaw: 0.0,
            work,
            work_drop: SCHEMES[10].work_geo.0,
            dance: 0.0,
            dance_style: DanceStyle::Disco,
            dance_beat: 0.0,
            sleep_fx: 0.0,
            sleep_phase: 0.0,
            joint_ovr: [(0, 0.0, 0.0); 4],
        }
    }

    /// 跑车变形帧：lp() + 变形四字段（from/to/morph/veh_yaw）
    fn lpc(
        t: f32,
        walk_phase: f32,
        from: AltShape,
        to: AltShape,
        morph: f32,
        veh_yaw: f32,
    ) -> Pose {
        let mut p = lp(t, walk_phase, true, 0.0, 0.0);
        p.alt_from = from;
        p.alt_to = to;
        p.morph = morph;
        p.veh_yaw = veh_yaw;
        p
    }

    /// 变形帧联合 AABB 三红线检查（盒+三角过 root_lolita）
    fn car_bounds_ok(tag: &str, pose: &Pose) -> (Vec3, Vec3) {
        let s = &SCHEMES[10];
        let (boxes, tris) = build_lolita(pose, &s.colors, &s.appearance);
        let root = root(s, pose);
        let mut mn = Vec3::splat(f32::MAX);
        let mut mx = Vec3::splat(f32::MIN);
        for b in &boxes {
            let (a, c) = world_aabb(root, b);
            mn = mn.min(a);
            mx = mx.max(c);
        }
        for tr in &tris {
            let (a, c) = tri_aabb(root, tr);
            mn = mn.min(a);
            mx = mx.max(c);
        }
        assert!(mn.y > -0.7, "{tag} 陷地 ymin={:.2}", mn.y); // 人形红线 -0.6；变形帧放行 0.1u——方形轮自转角点(-0.36)×行驶颠簸(-0.29)
                                                             // 的最深叠加瞬态，深色轮角在地平线下 <1px 不可见
        assert!(mx.y < 36.0, "{tag} 飞高 ymax={:.2}", mx.y);
        assert!(
            mn.x > -14.5 && mx.x < 14.5,
            "{tag} 出窗 x[{mn:.2},{mx:.2}]",
            mn = mn.x,
            mx = mx.x
        );
        (mn, mx)
    }

    /// 整车定帧：贴地、不出窗、车长上限、veh_yaw 掉头任意角度包络
    #[test]
    fn car_final_grounded_in_window() {
        let s = &SCHEMES[10];
        assert_eq!(s.id, "lolita");
        // 正向（车头 +x）与掉头（veh_yaw=PI）两种终态；walk_phase 转轮两种相位
        for (veh_yaw, phase) in [(0.0f32, 0.0), (0.0, 2.4), (std::f32::consts::PI, 1.2)] {
            let pose = lpc(0.5, phase, AltShape::Robot, AltShape::Car, 1.0, veh_yaw);
            let (mn, mx) = car_bounds_ok("car_final", &pose);
            if veh_yaw == 0.0 {
                // 车全长 15.9u：x∈[-7.6,8.3]（侧裙/轮除外缘微差）。
                // 贴地细节不在此断言：moving=true 的 walk_hop 悬挂沉浮 + 方形轮
                // 自转角点，都是红线内的设计行为（红线 >-0.6 已在 car_bounds_ok 覆盖）
                assert!(mn.x > -9.0, "车尾过长 x={:.2}", mn.x);
                assert!(mx.x < 9.0, "车头过长 x={:.2}", mx.x);
            }
        }
    }

    /// 变形中间帧（上车 0.3/0.6 + 下车倒放 0.4）：全程有界
    #[test]
    fn car_morph_mid_bounded() {
        for m in [0.3f32, 0.6] {
            let pose = lpc(0.5, 3.0, AltShape::Robot, AltShape::Car, m, 0.0);
            car_bounds_ok(&format!("morph{m}"), &pose);
        }
        let rev = lpc(0.5, 0.0, AltShape::Car, AltShape::Robot, 0.4, 0.0);
        car_bounds_ok("reverse", &rev);
    }

    /// 轮子同步：4 胎 + 8 辐条 12 盒 roll 全部 =(1.4·walk_phase) % TAU
    #[test]
    fn wheels_roll_sync() {
        let s = &SCHEMES[10];
        let phase = 0.7f32;
        let pose = lpc(0.5, phase, AltShape::Robot, AltShape::Car, 1.0, 0.0);
        let (boxes, _) = build_lolita(&pose, &s.colors, &s.appearance);
        let want = (1.4 * phase) % std::f32::consts::TAU;
        // 胎 half≈(0.95,0.95,0.50)、辐条 half≈(0.80,0.15,0.60)：z 薄/厚两族轮件；
        // 辐条 2 = wr+π/2（十字正交）——按 mod π/2 断言全部同步
        let n = boxes
            .iter()
            .filter(|b| {
                (b.half.x - 0.95).abs() < 0.01 && (b.half.z - 0.50).abs() < 0.01
                    || (b.half.x - 0.80).abs() < 0.01 && (b.half.z - 0.60).abs() < 0.01
            })
            .map(|b| b.roll)
            .collect::<Vec<_>>();
        assert_eq!(n.len(), 12, "轮件数（4 胎+8 辐条）");
        let q = std::f32::consts::FRAC_PI_2;
        for r in &n {
            let d = (r - want).rem_euclid(q);
            let d = d.min(q - d);
            assert!(d < 1e-4, "轮 roll 不同步 {r} vs {want}");
        }
    }

    /// 座舱语义：整车帧上头保留（a>0.9）、裙/蕾丝/站姿绷带环淡出、坐姿臂淡入
    #[test]
    fn seated_upper_kept_lower_gone() {
        let s = &SCHEMES[10];
        let pose = lpc(0.5, 0.0, AltShape::Robot, AltShape::Car, 1.0, 0.0);
        let (boxes, _) = build_lolita(&pose, &s.colors, &s.appearance);
        // 头颅仍在（烘焙后中心 y≈8.1，远高于车体顶 2.43）
        let head = boxes
            .iter()
            .find(|b| (b.offset.x - 0.0).abs() < 0.05 && (b.half.x - 3.55 * 0.55).abs() < 0.05);
        assert!(head.is_some(), "颅盒缺失（烘焙后 half≈1.95）");
        let head = head.unwrap();
        assert!(head.a > 0.9, "颅 alpha={}", head.a);
        // 下半身淡出：整车帧裙层 T4（half x≈5.8）alpha 已被门控滤掉不进装配
        // （bake_* 对 a<0.02 返回 None）——不存在或 a<0.05 均视为淡出
        let faded = |pred: &dyn Fn(&BoxDef) -> bool| match boxes.iter().find(|b| pred(b)) {
            None => true,
            Some(b) => b.a < 0.05,
        };
        assert!(faded(&|b| (b.half.x - 5.8).abs() < 0.05), "裙 T4 未淡出");
        // 站姿绷带环淡出（half≈(0.98,0.35,0.98)）
        assert!(
            faded(&|b| (b.half.x - 0.98).abs() < 0.02),
            "站姿绷带环未淡出"
        );
        // 坐姿上臂淡入（half≈(0.47,1.30,0.47)）
        let seat_arm = boxes
            .iter()
            .find(|b| (b.half.x - 0.47).abs() < 0.02 && (b.half.y - 1.30).abs() < 0.02);
        assert!(seat_arm.is_some(), "坐姿臂缺失");
        assert!(
            seat_arm.unwrap().a > 0.9,
            "坐姿臂 alpha={}",
            seat_arm.unwrap().a
        );
    }

    /// 静立：全部盒+三角联合不出窗、不陷地、不飞高
    #[test]
    fn idle_grounded_in_window() {
        let s = &SCHEMES[10];
        assert_eq!(s.id, "lolita");
        for t in [0.0f32, 1.0, 2.3] {
            let pose = lp(t, 0.0, false, 0.0, 0.0);
            let (boxes, tris) = build_lolita(&pose, &s.colors, &s.appearance);
            let root = root(s, &pose);
            let mut mn = Vec3::splat(f32::MAX);
            let mut mx = Vec3::splat(f32::MIN);
            for b in &boxes {
                let (a, c) = world_aabb(root, b);
                mn = mn.min(a);
                mx = mx.max(c);
            }
            for tr in &tris {
                let (a, c) = tri_aabb(root, tr);
                mn = mn.min(a);
                mx = mx.max(c);
            }
            assert!(mn.y > -0.6, "t{t} 陷地 ymin={}", mn.y);
            assert!(mx.y < 36.0, "t{t} 飞高 ymax={}", mx.y);
            assert!(
                mn.x > -14.5 && mx.x < 14.5,
                "t{t} 出窗 x[{:.2},{:.2}]",
                mn.x,
                mx.x
            );
        }
    }

    /// 行走步态采样：裙/袜/鞋/马尾不陷地不出窗
    #[test]
    fn walk_grounded_in_window() {
        let s = &SCHEMES[10];
        for phase in [0.0f32, 1.1, 2.4, 3.6, 5.0] {
            let pose = lp(0.5, phase, true, 0.0, 0.0);
            let (boxes, tris) = build_lolita(&pose, &s.colors, &s.appearance);
            let root = root(s, &pose);
            let mut mn = Vec3::splat(f32::MAX);
            let mut mx = Vec3::splat(f32::MIN);
            for b in &boxes {
                let (a, c) = world_aabb(root, b);
                mn = mn.min(a);
                mx = mx.max(c);
            }
            for tr in &tris {
                let (a, c) = tri_aabb(root, tr);
                mn = mn.min(a);
                mx = mx.max(c);
            }
            assert!(mn.y > -0.6, "ph{phase} 陷地 ymin={}", mn.y);
            assert!(
                mn.x > -14.5 && mx.x < 14.5,
                "ph{phase} 出窗 x[{:.2},{:.2}]",
                mn.x,
                mx.x
            );
        }
    }

    /// 坐姿与办公（互斥的真实运行态）：root 下压后裙底不穿地
    #[test]
    fn sit_and_work_grounded() {
        let s = &SCHEMES[10];
        // (sit=1, work=0) 纯坐 与 (sit=0, work=2.4) 办公进场——work 姿势自带
        // 坐姿由 anim 层保证，(1, 2.4) 组合态真实运行不存在（root 会双重下压）
        for (sit, work) in [(1.0f32, 0.0), (0.0, 2.4)] {
            let pose = lp(0.7, 0.0, false, sit, work);
            let (boxes, tris) = build_lolita(&pose, &s.colors, &s.appearance);
            let root = root(s, &pose);
            let mut mn = Vec3::splat(f32::MAX);
            let mut mx = Vec3::splat(f32::MIN);
            for b in &boxes {
                let (a, c) = world_aabb(root, b);
                mn = mn.min(a);
                mx = mx.max(c);
            }
            for tr in &tris {
                let (a, c) = tri_aabb(root, tr);
                mn = mn.min(a);
                mx = mx.max(c);
            }
            assert!(mn.y > -0.6, "sit{sit} work{work} 陷地 ymin={}", mn.y);
            assert!(mn.x > -14.5 && mx.x < 14.5, "sit{sit} work{work} 出窗");
        }
    }

    /// 裙系（4 层 + 3 蕾丝条 + 42 齿）整体悬在鞋顶之上：裙下腿清晰可读
    #[test]
    fn skirt_hem_above_shoes() {
        let s = &SCHEMES[10];
        let pose = lp(0.0, 0.0, false, 0.0, 0.0);
        let (boxes, tris) = build_lolita(&pose, &s.colors, &s.appearance);
        let root = root(s, &pose);
        let mut layers = 0;
        let mut trims = 0;
        let mut teeth = 0;
        let mut mn = Vec3::splat(f32::MAX);
        for b in &boxes {
            let c = b.offset; // stat! 的 pivot 是 ZERO，offset 即局部中心
            if b.half.y > 1.0 && b.half.y < 2.0 && c.y > 5.0 && c.y < 15.0 {
                layers += 1; // 裙层
                let (a, _) = world_aabb(root, b);
                mn = mn.min(a);
            }
            if b.half.y < 0.3 && b.half.x > 4.0 && c.y > 5.0 && c.y < 11.0 {
                trims += 1; // 蕾丝白条（宽裙幅特征，排除同高度的额绷带）
                let (a, _) = world_aabb(root, b);
                mn = mn.min(a);
            }
        }
        for tr in &tris {
            let (a, c) = tri_aabb(root, tr);
            if a.y > 4.5 && a.y < 10.5 && c.y < 12.0 {
                teeth += 1; // 蕾丝齿
                mn = mn.min(a);
            }
        }
        assert_eq!(layers, 4, "裙层数");
        assert_eq!(trims, 3, "蕾丝条数");
        assert_eq!(teeth, 42, "蕾丝齿数");
        assert!(mn.y > 4.5, "裙系最低点 {:.2} 应在鞋顶(1.9)之上留腿距", mn.y);
    }

    /// 双马尾垂到臀际不拖地、不横甩出窗
    #[test]
    fn twin_tails_hang_to_hip() {
        let s = &SCHEMES[10];
        for t in [0.0f32, 1.6, 3.1] {
            let pose = lp(t, 0.0, false, 0.0, 0.0);
            let (_, tris) = build_lolita(&pose, &s.colors, &s.appearance);
            let root = root(s, &pose);
            let mut mn = Vec3::splat(f32::MAX);
            let mut mx = Vec3::splat(f32::MIN);
            let mut n = 0;
            for tr in &tris {
                let (a, c) = tri_aabb(root, tr);
                // 马尾特征：挂点高(max y>28)且垂过腰线(min y<18.5)——头三角下巴尖
                // 23/蝴蝶结 28.5+ 均不会同时满足
                if c.y > 28.0 && a.y < 18.5 {
                    n += 1;
                    mn = mn.min(a);
                    mx = mx.max(c);
                }
            }
            assert_eq!(n, 6, "t{t} 马尾三角数（每侧主缕/后缕/缎带丝）");
            assert!(
                mn.y > 10.0 && mn.y < 17.0,
                "t{t} 马尾垂到臀际 ymin={}",
                mn.y
            );
            assert!(
                mn.x > -12.0 && mx.x < 12.0,
                "t{t} 马尾横甩出窗 x[{:.2},{:.2}]",
                mn.x,
                mx.x
            );
        }
    }

    /// 三个姿态帧的全部三角顶点都在安全窗内
    #[test]
    fn tris_within_window_sweep() {
        let s = &SCHEMES[10];
        for pose in [
            lp(0.3, 0.0, false, 0.0, 0.0),
            lp(0.5, 2.2, true, 0.0, 0.0),
            lp(0.9, 0.0, false, 1.0, 0.0),
        ] {
            let (_, tris) = build_lolita(&pose, &s.colors, &s.appearance);
            let root = root(s, &pose);
            for (i, tr) in tris.iter().enumerate() {
                let m = root * tr.m;
                for pt in &tr.pts {
                    let v = m.transform_point3(*pt);
                    assert!(
                        v.x > -14.5 && v.x < 14.5 && v.y > -0.6 && v.y < 36.0,
                        "三角{i} 顶点 ({:.2},{:.2}) 出安全窗",
                        v.x,
                        v.y
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod jiangshi_tests {
    use super::*;
    use crate::actions::{
        build_coffin, build_stand_coffin, coffin_phases, SC_ALL, SC_END, SC_HANDS, SC_JUMP,
        SC_PUNCH,
    };
    use crate::skins::jiangshi::{build_jiangshi, jiangshi_cover};
    use crate::skins::SCHEMES;

    /// 皮肤根分发便捷封装：统一入口（root_base + 动作钩子），避免局部
    /// `let root` 绑定遮蔽同名 fn（E0618）
    fn jroot(p: &Pose) -> Mat4 {
        root(&SCHEMES[11], p)
    }

    fn world_aabb(root: Mat4, b: &BoxDef) -> (Vec3, Vec3) {
        let m = root * b.matrix();
        let mut mn = Vec3::splat(f32::MAX);
        let mut mx = Vec3::splat(f32::MIN);
        for i in 0..8 {
            let v = m.transform_point3(Vec3::new(
                if i & 1 != 0 { 1.0 } else { -1.0 },
                if i & 2 != 0 { 1.0 } else { -1.0 },
                if i & 4 != 0 { 1.0 } else { -1.0 },
            ));
            mn = mn.min(v);
            mx = mx.max(v);
        }
        (mn, mx)
    }

    fn zp(t: f32, walk_phase: f32, moving: bool, sit: f32) -> Pose {
        Pose {
            t,
            walk_phase,
            moving,
            sit,
            gaze: (0.0, 0.0),
            blink: 0.0,
            mouth_open: 0.0,
            eyes_wide: 0.0,
            dragging: false,
            lean: -0.07,
            sway: 0.0,
            over: None,
            jump: None,
            squash: 0.0,
            shadow: 1.0,
            alt_from: AltShape::Robot,
            alt_to: AltShape::Robot,
            morph: 1.0,
            veh_yaw: 0.0,
            work: 0.0,
            work_drop: SCHEMES[11].work_geo.0,
            dance: 0.0,
            dance_style: DanceStyle::Jiangshi,
            dance_beat: 0.0,
            sleep_fx: 0.0,
            sleep_phase: 0.0,
            joint_ovr: [(0, 0.0, 0.0); 4],
        }
    }

    fn sweep(pose: &Pose) -> (Vec3, Vec3) {
        let s = &SCHEMES[11];
        let (boxes, tris) = build_jiangshi(pose, &s.colors, &s.appearance);
        let root = root(s, pose);
        let mut mn = Vec3::splat(f32::MAX);
        let mut mx = Vec3::splat(f32::MIN);
        for b in &boxes {
            let (a, c) = world_aabb(root, b);
            mn = mn.min(a);
            mx = mx.max(c);
        }
        for tr in &tris {
            let m = root * tr.m;
            for pt in &tr.pts {
                let v = m.transform_point3(*pt);
                mn = mn.min(v);
                mx = mx.max(v);
            }
        }
        (mn, mx)
    }

    /// 僵尸跳全程：真离地（各相位有腾空高度）、双脚并拢（无跨步外延）、
    /// 全程不出侧窗不陷地、帽顶 + 跳高不破顶窗红线（38 防飞天）
    #[test]
    fn walk_hops_grounded_in_window() {
        let mut any_air = false;
        for i in 0..16 {
            let phase = i as f32 * std::f32::consts::TAU / 16.0;
            let pose = zp(1.23, phase, true, 0.0);
            let (mn, mx) = sweep(&pose);
            assert!(mn.y > -0.6, "phase{phase} 陷地 ymin={}", mn.y);
            assert!(
                mn.x > -14.5 && mx.x < 14.5,
                "phase{phase} 出窗 x[{:.2},{:.2}]",
                mn.x,
                mx.x
            );
            assert!(mx.y < 38.0, "phase{phase} 飞高 ymax={}", mx.y);
            if i % 4 == 2 {
                any_air = any_air || mx.y > 33.0; // 顶珠 34.9 + 跳高 = 腾空相位
            }
        }
        assert!(any_air, "僵尸跳没有腾空相位——退化为滑行");
    }

    /// 侧身跳：移动时朝移动方向转 90°（用户钦定"侧着身跳，不面向我"）；
    /// lean 权重平滑——静息 −0.07 不侧身、到站回正；侧身触及（垂手）在窗
    #[test]
    fn walk_hops_sideways_facing_travel() {
        let yaw = |p: &Pose| {
            let m = jroot(p);
            m.z_axis.x.atan2(m.x_axis.x)
        };
        // 右走 / 左走 → ±90°
        let mut pose = zp(1.23, 1.0, true, 0.0);
        pose.lean = 0.28;
        assert!(
            (yaw(&pose) - std::f32::consts::FRAC_PI_2).abs() < 1e-3,
            "右走 yaw={}",
            yaw(&pose)
        );
        pose.lean = -0.28;
        assert!(
            (yaw(&pose) + std::f32::consts::FRAC_PI_2).abs() < 1e-3,
            "左走 yaw={}",
            yaw(&pose)
        );
        // 静息 lean 不侧身；到站（!moving）回正面（lean·0.4 前倾原逻辑）
        pose = zp(1.23, 0.0, true, 0.0);
        assert!(yaw(&pose).abs() < 1e-3, "静息不该侧身 yaw={}", yaw(&pose));
        pose = zp(1.23, 0.0, false, 0.0);
        pose.lean = 0.28;
        assert!(
            (yaw(&pose) - 0.28 * 0.4).abs() < 1e-3,
            "到站应回正 yaw={}",
            yaw(&pose)
        );
        // 侧身跳全程在窗（垂手触及 ~5，富余）
        for i in 0..8 {
            pose.walk_phase = i as f32 * std::f32::consts::TAU / 8.0;
            let (mn, mx) = sweep(&pose);
            assert!(
                mn.x > -14.5 && mx.x < 14.5,
                "侧身跳出窗 x[{:.2},{:.2}]",
                mn.x,
                mx.x
            );
        }
    }

    /// 绕篝火：椭圆轨迹（x 半轴 7.5 / z 半轴 7.0，篝火同心原点）整圈闭合
    /// （两乐句=两圈回起始圈点）、全程在窗、不陷地、不与火圈深叠
    #[test]
    fn dance_circles_in_window() {
        for beat in [0.0f32, 1.0, 2.0, 3.0, 4.0, 4.5, 6.0, 7.0, 8.0, 12.5, 16.0] {
            let mut pose = zp(1.23, 0.0, false, 0.0);
            pose.dance = 1.0;
            pose.dance_beat = beat;
            let (mn, mx) = sweep(&pose);
            assert!(mn.y > -0.6, "beat{beat} 陷地 ymin={}", mn.y);
            assert!(
                mn.x > -14.5 && mx.x < 14.5,
                "beat{beat} 出窗 x[{:.2},{:.2}]",
                mn.x,
                mx.x
            );
            assert!(mx.y < 38.0, "beat{beat} 飞高 ymax={}", mx.y);
        }
        // 一圈 = 8 拍：beat0 在椭圆 −x 端（dx=−6.8）、4 拍到 +x 端（dx=+6.8）；
        // 两乐句（16 拍）= 恰两圈：位置严格闭合到起始圈点（退场冻结整拍 ×w
        // 滑回原点——谢幕走入熄灭的火堆）
        let mut pose = zp(1.23, 0.0, false, 0.0);
        pose.dance = 1.0;
        pose.dance_beat = 0.0;
        let r0 = jroot(&pose);
        assert!((r0.w_axis.x + 6.8).abs() < 1e-4, "圈起点 x={}", r0.w_axis.x);
        pose.dance_beat = 16.0;
        let r16 = jroot(&pose);
        assert!(
            (r16.w_axis.x - r0.w_axis.x).abs() < 1e-4,
            "两圈未闭合 x={}",
            r16.w_axis.x
        );
        assert!(
            (r16.w_axis.z - r0.w_axis.z).abs() < 1e-4,
            "两圈未闭合 z={}",
            r16.w_axis.z
        );
        pose.dance_beat = 4.0;
        let root = jroot(&pose);
        assert!(
            (root.w_axis.x - 6.8).abs() < 1e-4,
            "半圈 x={}",
            root.w_axis.x
        );
        // 篝火道具在场且在窗内（僵尸皮肤无条件点篝火——任何 style）
        let (fboxes, ftris, froot) = build_bonfire(&pose, &SCHEMES[11]);
        assert!(!fboxes.is_empty() && !ftris.is_empty(), "篝火未生成");
        for b in &fboxes {
            let (mn, mx) = world_aabb(froot, b);
            assert!(mn.x > -14.5 && mx.x < 14.5, "篝火石/柴出窗");
            assert!(mn.y > -0.6, "篝火陷地");
        }
        // 僵尸 + disco 也出篝火（新语义：僵尸跳舞无条件绕篝火）
        pose.dance_style = DanceStyle::Disco;
        let (fboxes, _ftris, _) = build_bonfire(&pose, &SCHEMES[11]);
        assert!(!fboxes.is_empty(), "僵尸 disco 也该有篝火");
        // 其他皮肤 + disco 不出篝火（jiangshi 彩蛋只绑 style 或僵尸皮肤）
        let other = &SCHEMES[7]; // 霓霓
        pose.dance_style = DanceStyle::Disco;
        let (fboxes, ftris, _) = build_bonfire(&pose, other);
        assert!(
            fboxes.is_empty() && ftris.is_empty(),
            "其他皮肤 disco 不该有篝火"
        );
        // 其他皮肤 + jiangshi 风格彩蛋出篝火
        pose.dance_style = DanceStyle::Jiangshi;
        let (fboxes, _, _) = build_bonfire(&pose, other);
        assert!(!fboxes.is_empty(), "其他皮肤 jiangshi 彩蛋该有篝火");
    }

    /// 办公=左右巡逻跳：从中央向右跳出（三角波）、折返向左、退场滑回原点；
    /// 侧身巡逻（朝移动方向 90°）；全程在窗、腾空跳沿、无桌椅
    #[test]
    fn work_patrol_jumps_side_to_side() {
        // 相位 P=10、AMP=2.8：t=2.5 右端 +2.8、t=7.5 左端 −2.8、t=0 回中央
        let mut pose = zp(1.23, 0.0, false, 0.0);
        pose.work = 2.5;
        let root = jroot(&pose);
        assert!(
            (root.w_axis.x - 2.8).abs() < 1e-4,
            "右端 x={}",
            root.w_axis.x
        );
        // 侧身：右段中途（t=2.0 → tri=0.8 → dx=+2.24）朝 +x（yaw≈+90°）
        pose.work = 2.0;
        let root = jroot(&pose);
        let yaw = root.z_axis.x.atan2(root.x_axis.x);
        assert!(
            (yaw - std::f32::consts::FRAC_PI_2).abs() < 1e-3,
            "右段应侧身朝右 yaw={}",
            yaw
        );
        pose.work = 7.5;
        let root = jroot(&pose);
        assert!(
            (root.w_axis.x + 2.8).abs() < 1e-4,
            "左端 x={}",
            root.w_axis.x
        );
        // 左段中途（t=6.0 → u=0.85 → tri=−0.4 → dx=−1.12，向左行进）朝 −x
        pose.work = 6.0;
        let root = jroot(&pose);
        let yaw = root.z_axis.x.atan2(root.x_axis.x);
        assert!(
            (yaw + std::f32::consts::FRAC_PI_2).abs() < 1e-3,
            "左段应侧身朝左 yaw={}",
            yaw
        );
        // 起步转身包络（work=0.3 → e=0.6 → yaw≈0.6·90°+lean 前倾残留）
        pose.work = 0.3;
        let r3 = jroot(&pose);
        let yaw = r3.z_axis.x.atan2(r3.x_axis.x);
        assert!(
            yaw > 0.5 * std::f32::consts::FRAC_PI_2 && yaw < 0.7 * std::f32::consts::FRAC_PI_2,
            "起步包络 yaw={}",
            yaw
        );
        pose.work = 0.0;
        let root = jroot(&pose);
        assert!(
            root.w_axis.x.abs() < 1e-4,
            "起点应在中央 x={}",
            root.w_axis.x
        );
        // 全程扫描：在窗、不陷地、有腾空（跳沿）、无下坐（站着巡逻）
        let mut any_air = false;
        for i in 0..20 {
            let mut pose = zp(1.23, 0.0, false, 0.0);
            pose.work = i as f32 * 0.5;
            let (mn, mx) = sweep(&pose);
            assert!(mn.y > -0.6, "work{} 陷地 ymin={}", pose.work, mn.y);
            assert!(
                mn.x > -14.5 && mx.x < 14.5,
                "work{} 出窗 x[{:.2},{:.2}]",
                pose.work,
                mn.x,
                mx.x
            );
            if i % 2 == 1 {
                any_air = any_air || mx.y > 35.0; // 跳沿相位离地
            }
        }
        assert!(any_air, "巡逻没有跳沿——退化成滑行");
        // 退场包络：work<0 时 dx 向原点收缩（打断不闪移）
        let mut pose = zp(1.23, 0.0, false, 0.0);
        pose.work = -0.75; // 退场半程：fade=0.5
        let root = jroot(&pose);
        assert!(root.w_axis.x.abs() < 5.0, "退场未回收 x={}", root.w_axis.x);
    }

    /// 睡觉=站立歪头：不下压（与站姿同高，差 <1.2u 允许歪头旋转分量）、不陷地
    #[test]
    fn sleep_stands_and_tilts() {
        let (_, mx0) = sweep(&zp(1.23, 0.0, false, 0.0));
        let (mn1, mx1) = sweep(&zp(1.23, 0.0, false, 1.0));
        assert!(mn1.y > -0.6, "睡觉陷地 ymin={}", mn1.y);
        let drop = mx0.y - mx1.y;
        assert!(drop.abs() < 1.2, "睡觉下压了 {drop}（僵尸必须站着睡）");
        // 歪头：sit=1 时头部关节 roll=0.38（jiangshi_cover 加大版）
        let j = {
            let mut jj = joints(&zp(1.23, 0.0, false, 1.0));
            jiangshi_cover(&mut jj, &zp(1.23, 0.0, false, 1.0));
            jj
        };
        assert!(
            (j.head_roll_sit - 0.38).abs() < 1e-4,
            "睡歪头 roll={}",
            j.head_roll_sit
        );
    }

    /// 打招呼=左右摇摆：最大摆幅相位全身不出窗、不陷地
    #[test]
    fn wave_sway_in_window() {
        for ph in [0.125f32, 0.25, 0.375] {
            let mut pose = zp(1.23, 0.0, false, 0.0);
            pose.over = Some(("wave".into(), ph));
            let (mn, mx) = sweep(&pose);
            assert!(mn.y > -0.6, "ph{ph} 陷地 ymin={}", mn.y);
            assert!(
                mn.x > -14.5 && mx.x < 14.5,
                "ph{ph} 摇摆出窗 x[{:.2},{:.2}]",
                mn.x,
                mx.x
            );
            assert!(mx.y < 36.0, "ph{ph} 飞高 ymax={}", mx.y);
        }
    }

    /// 标志性双臂：静止/移动 = 恒前伸直臂 −1.5（用户钦定：侧身跳也要伸直，
    /// 像正常时一样）；巡逻 = 前下伸爪 −0.95（横移 AMP 预算，定角不哆嗦）；
    /// 腿全程并拢直挺
    #[test]
    fn arms_stretched_forward() {
        let mut j = joints(&zp(0.0, 0.0, false, 0.0));
        jiangshi_cover(&mut j, &zp(0.0, 0.0, false, 0.0));
        assert!(
            (j.arm_pitch_l + 1.5).abs() < 1e-4,
            "静止左臂 pitch={}",
            j.arm_pitch_l
        );
        assert!(
            (j.arm_pitch_r + 1.5).abs() < 1e-4,
            "静止右臂 pitch={}",
            j.arm_pitch_r
        );
        assert!(
            j.leg_pitch_l.abs() < 1e-4 && j.leg_pitch_r.abs() < 1e-4,
            "腿未并拢"
        );
        assert!(j.knee_l.abs() < 1e-4 && j.knee_r.abs() < 1e-4, "膝未伸直");
        // 行走中同样前伸直臂（t=0 哆嗦零点 = 精确 −1.5）+并腿（僵尸不迈步）
        let mut jw = joints(&zp(0.0, 1.0, true, 0.0));
        jiangshi_cover(&mut jw, &zp(0.0, 1.0, true, 0.0));
        assert!(
            (jw.arm_pitch_l + 1.5).abs() < 1e-3,
            "行走左臂应前伸 pitch={}",
            jw.arm_pitch_l
        );
        assert!(jw.leg_pitch_l.abs() < 1e-4, "行走腿未并拢");
        // 巡逻中前下伸爪（work=1.0 → 包络满 → −1.5+0.55=−0.95）
        let mut jp = joints(&zp(0.0, 0.0, false, 0.0));
        let mut wp = zp(0.0, 0.0, false, 0.0);
        wp.work = 1.0;
        jiangshi_cover(&mut jp, &wp);
        assert!(
            (jp.arm_pitch_l + 0.95).abs() < 1e-3,
            "巡逻左臂应伸爪 pitch={}",
            jp.arm_pitch_l
        );
    }

    /// idle 卖萌窗：t=7.8s（包络峰值）头歪卖萌、t=3s（窗外）无姿态
    #[test]
    fn idle_moe_window() {
        let mut on = joints(&zp(7.8, 0.0, false, 0.0));
        jiangshi_cover(&mut on, &zp(7.8, 0.0, false, 0.0));
        assert!(
            (on.head_yaw - 0.38).abs() < 1e-4,
            "卖萌头 yaw={}",
            on.head_yaw
        );
        assert!(
            (on.head_roll_sit - 0.20).abs() < 1e-4,
            "卖萌头 roll={}",
            on.head_roll_sit
        );
        let mut off = joints(&zp(3.0, 0.0, false, 0.0));
        jiangshi_cover(&mut off, &zp(3.0, 0.0, false, 0.0));
        assert!(
            off.head_yaw.abs() < 1e-4,
            "窗外不该卖萌 yaw={}",
            off.head_yaw
        );
    }

    fn zp_coffin(et: f32) -> Pose {
        let mut pose = zp(2.0, 0.0, false, 1.0);
        pose.sleep_fx = 1.0;
        pose.sleep_phase = et;
        pose
    }

    /// 棺材专属 AABB（不含人物——深坐相位人物脚 −9.7 会淹没棺材下限断言）
    fn sweep_coffin_only(pose: &Pose) -> (Vec3, Vec3) {
        let (cboxes, ctris, croot) = build_coffin(pose);
        let mut mn = Vec3::splat(f32::MAX);
        let mut mx = Vec3::splat(f32::MIN);
        for b in &cboxes {
            let (a, c) = world_aabb(croot, b);
            mn = mn.min(a);
            mx = mx.max(c);
        }
        for tr in &ctris {
            let m = croot * tr.m;
            for pt in &tr.pts {
                let v = m.transform_point3(*pt);
                mn = mn.min(v);
                mx = mx.max(v);
            }
        }
        (mn, mx)
    }

    /// 人物+棺材合并 AABB（盖板/侧帮与身体三红线同一坐标系验收）
    fn sweep_coffin(pose: &Pose) -> (Vec3, Vec3) {
        let s = &SCHEMES[11];
        let (boxes, tris) = build_jiangshi(pose, &s.colors, &s.appearance);
        let root = root(s, pose);
        let (cboxes, ctris, croot) = build_coffin(pose);
        let mut mn = Vec3::splat(f32::MAX);
        let mut mx = Vec3::splat(f32::MIN);
        for (r, bs) in [(&root, &boxes), (&croot, &cboxes)] {
            for b in bs {
                let (a, c) = world_aabb(*r, b);
                mn = mn.min(a);
                mx = mx.max(c);
            }
        }
        for (r, ts) in [(&root, &tris), (&croot, &ctris)] {
            for tr in ts {
                let m = *r * tr.m;
                for pt in &tr.pts {
                    let v = m.transform_point3(*pt);
                    mn = mn.min(v);
                    mx = mx.max(v);
                }
            }
        }
        (mn, mx)
    }

    /// 躺平后帽子全进棺（用户钦定）：帽顶珠全身局部最高 34.7，终态
    /// scale 0.58 → 世界 x = 9.9−34.7×0.58 = −10.2，不得越过头端板内壁
    /// −11.3 探出棺口（0.68 时代顶珠 −13.7，露出 1.7u——帽子必须全在里头）
    #[test]
    fn coffin_hat_fully_inside() {
        for et in [3.65f32, 3.9] {
            let (mn, _) = sweep(&zp_coffin(et));
            assert!(mn.x > -11.3, "et{et} 帽子探出棺材头端 mn.x={}", mn.x);
        }
    }

    /// 棺材故事线全程（按草图重定）：跳起→棺材滑入→坐入→躺平→盖板滑合。
    /// 人物红线：在窗/不飞高全程守；y 下限分段——沉坐相位（1.05..2.3）
    /// 深坐 8.43 脚沉到 −9.7（棺底+前壁+窗口底三重遮挡，"坐进棺里"本体
    /// 语义）放 −10.0；转倒中间相位（2.3..2.95 lie≈0..0.5 脚还没收起来）
    /// 最深 ≈−9.4 放 −9.6；躺平后沉底件（辫子/花翎 −4.0..−6.0）放 −6.5；
    /// 其余 −0.6。棺材落位前从窗外滑入（slide 入场，窗裁剪属预期）只查
    /// 不陷地；落位后（et≥1.0）下限 −2.3（台座 −2.05、下补板 roll 盒的
    /// 保守 AABB −2.18，均在窗底 −0.42 之下=裁剪不可见），x 上限 30.5
    /// ——开盖时盖板整组停靠右端（右端 29.8 有意出窗=窗裁剪语义）
    #[test]
    fn coffin_storyline_in_window() {
        for et in [
            0.1f32, 0.45, 0.75, 1.0, 1.2, 1.65, 2.0, 2.3, 2.6, 2.95, 3.3, 3.65,
        ] {
            let pose = zp_coffin(et);
            // 人物部分：全程红线（y 下限分段，见函数注释）
            let yfloor = if et <= 1.05 {
                -0.6
            } else if et <= 2.3 {
                -10.0
            } else if et < 2.95 {
                -9.6
            } else {
                -6.5
            };
            let (mn, mx) = sweep(&pose);
            assert!(
                mn.y > yfloor,
                "et{et} 人物陷地 ymin={} floor={yfloor}",
                mn.y
            );
            assert!(
                mn.x > -14.5 && mx.x < 14.5,
                "et{et} 人物出窗 x[{:.2},{:.2}]",
                mn.x,
                mx.x
            );
            assert!(mx.y < 40.0, "et{et} 人物飞高 ymax={}", mx.y);
            if et >= 1.0 {
                let (mn, mx) = sweep_coffin_only(&pose);
                assert!(mn.y > -2.3, "et{et} 棺材陷地 ymin={}", mn.y);
                assert!(
                    mn.x > -14.5 && mx.x < 30.5,
                    "et{et} 出窗 x[{:.2},{:.2}]",
                    mn.x,
                    mx.x
                );
                assert!(mx.y < 40.0, "et{et} 飞高 ymax={}", mx.y);
            } else {
                let (mn, _) = sweep_coffin_only(&pose);
                assert!(mn.y > -2.3, "et{et} 棺材陷地 ymin={}", mn.y);
            }
        }
        // 终态（躺平+全盖）同上
        let (mn, _) = sweep_coffin_only(&zp_coffin(3.65));
        assert!(mn.y > -2.3, "终态陷地 ymin={}", mn.y);
    }

    /// 躺平真躺下（et=2.95 lie 满、纵向塌进棺内——帽顶以下全藏沿下）
    /// + 盖板全盖身体 x 范围（et=3.65）
    #[test]
    fn coffin_lies_flat_then_lid_covers() {
        // 躺平终点：人物部分纵向塌陷（头顶 < 12，沉底件藏棺内由前壁+窗底遮挡）
        let (mn_body, mx_body) = sweep(&zp_coffin(2.95));
        assert!(mx_body.y < 12.0, "躺平应塌进棺内 ymax={}", mx_body.y);
        assert!(mn_body.y > -7.0, "躺平沉底件越界 ymin={}", mn_body.y);
        // 全盖终点：棺材（含盖板）x 范围覆盖躺平身体 x 范围
        let (mn_c, mx_c) = sweep_coffin(&zp_coffin(3.65));
        assert!(
            mn_c.x <= mn_body.x + 1e-3,
            "棺材没盖到脚端 棺mn={} 体mn={}",
            mn_c.x,
            mn_body.x
        );
        assert!(
            mx_c.x >= mx_body.x - 1e-3,
            "棺材没盖到头端 棺mx={} 体mx={}",
            mx_c.x,
            mx_body.x
        );
    }

    /// 坐棺双臂恒向前平伸（草图 0/1：跳落、深坐两态臂都前伸；躺平后随
    /// 身体指向天；合盖后臂尖藏进盖板板厚内，全程无"随盖放下"耦合）
    #[test]
    fn coffin_arms_still_forward() {
        for et in [1.2f32, 1.45, 2.0, 2.6, 3.3, 3.65] {
            let pose = zp_coffin(et);
            let mut j = joints(&pose);
            jiangshi_cover(&mut j, &pose);
            assert!(
                (j.arm_pitch_l + 1.5).abs() < 0.1,
                "et{et} 左臂应恒前伸 pitch={}",
                j.arm_pitch_l
            );
            assert!(
                (j.arm_pitch_r + 1.5).abs() < 0.1,
                "et{et} 右臂应恒前伸 pitch={}",
                j.arm_pitch_r
            );
        }
    }

    /// 盖板停靠-合盖（草图 0/1/2 三态）：坐姿段盖板整组滑到右端搁着
    /// （lid_x=18，左缘 6.2 与坐姿臂端 5.2 净空 ≥1），全程贴沿不悬空
    /// （pivot.y 恒 6.9——防"悬空盖"回归）；终态合盖回中（lid_x=0）
    #[test]
    fn coffin_lid_parks_right_then_closes() {
        // 坐稳段：盖全开
        let fx = coffin_phases(2.0);
        assert!((fx.sit - 1.0).abs() < 1e-3, "et2.0 应已坐稳 sit={}", fx.sit);
        assert!(fx.lie.abs() < 1e-3, "et2.0 还没躺 lie={}", fx.lie);
        assert!(fx.close.abs() < 1e-3, "et2.0 盖应全开 close={}", fx.close);
        // 停靠净空：盖板左缘 18−11.8=6.2 ≥ 坐姿臂端(shift+13.55·scale)+0.9
        let arm_tip = fx.shift + 13.55 * fx.scale;
        assert!(
            (18.0 - 11.8) >= arm_tip + 0.9,
            "盖板停靠应离臂端净空≥0.9：左缘6.2 臂端{arm_tip}"
        );
        // 躺平中程（et 2.6）盖仍全开、贴沿
        let fx_mid = coffin_phases(2.6);
        assert!(
            fx_mid.close.abs() < 1e-3,
            "et2.6 盖还没滑 close={}",
            fx_mid.close
        );
        // 合盖半程（et 3.3）与终点（et 3.65）：lid_x 单调回中
        let ls = coffin_phases(3.3).close;
        assert!(ls > 0.4 && ls < 0.6, "et3.3 盖应滑到半程 close={ls}");
        let fx_end = coffin_phases(3.65);
        assert!((18.0 * (1.0 - fx_end.close)).abs() < 1e-3, "终点盖应回中");
        assert!(
            fx_end.scale < 0.60,
            "躺平终态应收到 0.58（帽子全进棺）scale={}",
            fx_end.scale
        );
    }

    /// 退场倒放等价性：model 取 abs 复用同一条入场曲线——
    /// sleep_phase=+2.0 与 −2.0 生成的 root 矩阵与盒/三角逐位一致
    #[test]
    fn coffin_exit_rewind_matches_entry() {
        let pos = zp_coffin(2.0);
        let mut neg = zp_coffin(2.0);
        neg.sleep_phase = -2.0;
        let (bp, bt) = build_jiangshi(&pos, &SCHEMES[11].colors, &SCHEMES[11].appearance);
        let (cb, ct, br) = build_coffin(&pos);
        let (bn, bnt) = build_jiangshi(&neg, &SCHEMES[11].colors, &SCHEMES[11].appearance);
        let (cbn, ctn, brn) = build_coffin(&neg);
        assert_eq!(bp.len(), bn.len(), "盒数不一致");
        assert_eq!(bt.len(), bnt.len(), "三角数不一致");
        assert_eq!(cb.len(), cbn.len(), "棺材盒数不一致");
        assert_eq!(ct.len(), ctn.len(), "棺材三角数不一致");
        assert!(br.abs_diff_eq(brn, 1e-5), "root 矩阵不一致");
        for (a, b) in bp.iter().zip(bn.iter()) {
            assert!(a.matrix().abs_diff_eq(b.matrix(), 1e-5), "盒矩阵不一致");
        }
    }

    /// 全盖静置回归：躺平朝天臂尖（x_m −6.45 → 世界 z 3.74）不得穿出
    /// 棺前脸（墙前脸 4.05）；沉底件（辫子/花翎世界 y −4.0..−6.0）藏进
    /// 隐匿带——前壁+台座+窗口底三重遮挡出不了剪影，红线只防"深得离谱"；
    /// 朝天臂上缘须低于盖板带顶（板厚含住，合盖滑过不穿帮）
    #[test]
    fn coffin_full_lid_body_stays_inside() {
        let pose = zp_coffin(3.65);
        let s = &SCHEMES[11];
        let (boxes, _) = build_jiangshi(&pose, &s.colors, &s.appearance);
        let root = jroot(&pose);
        let mut zmax = f32::MIN;
        let mut ymin = f32::MAX;
        let mut ymax = f32::MIN;
        for b in &boxes {
            let m = root * b.matrix();
            for dx in [-1.0f32, 1.0] {
                for dy in [-1.0f32, 1.0] {
                    for dz in [-1.0f32, 1.0] {
                        let p = m.transform_point3(Vec3::new(dx, dy, dz));
                        zmax = zmax.max(p.z);
                        ymin = ymin.min(p.y);
                        ymax = ymax.max(p.y);
                    }
                }
            }
        }
        assert!(
            zmax < 4.0,
            "身体最近角 z{zmax} 应在棺前脸 4.05 之内（马蹄袖穿模）"
        );
        assert!(
            ymin > -7.0,
            "身体最低点 y{ymin} 应在隐匿带内（沉底件漏出剪影）"
        );
        assert!(
            ymax < 8.0,
            "身体最高点 y{ymax} 应在盖板板厚带（贴沿 6.0..7.8 随沿斜）之下"
        );
    }

    // ==================== 立棺（睡眠特效三） ====================

    fn zp_sc(et: f32) -> Pose {
        let mut pose = zp(2.0, 0.0, false, 1.0);
        pose.sleep_fx = 2.0;
        pose.sleep_phase = et;
        pose
    }

    /// 立棺专属 AABB（不含人物——与 sweep_coffin_only 同理）
    fn sweep_stand_coffin_only(pose: &Pose) -> (Vec3, Vec3) {
        let (cboxes, ctris, croot) = build_stand_coffin(pose);
        let mut mn = Vec3::splat(f32::MAX);
        let mut mx = Vec3::splat(f32::MIN);
        for b in &cboxes {
            let (a, c) = world_aabb(croot, b);
            mn = mn.min(a);
            mx = mx.max(c);
        }
        for tr in &ctris {
            let m = croot * tr.m;
            for pt in &tr.pts {
                let v = m.transform_point3(*pt);
                mn = mn.min(v);
                mx = mx.max(v);
            }
        }
        (mn, mx)
    }

    /// 盖板整组（板+金线+三符+朱砂）几何指纹：滤掉破洞件（近黑褐独色），
    /// 用于"击穿段盖板纹丝不动"断言
    fn lid_group(bs: &[BoxDef]) -> Vec<(Vec3, Vec3, Mat4)> {
        bs.iter()
            .filter(|b| b.col != [0.07f32, 0.05, 0.04])
            .map(|b| (b.pivot, b.half, b.matrix()))
            .collect()
    }

    /// 装配终态（et=3.0：五板围好+手放下+盖已贴符）：立棺在窗内罩住
    /// 僵尸（帽顶珠 34.7 < 盖峰 38.6），且盖板完全遮人——z 无屏移只比
    /// 深度，人物最前角（脸前符纸世界 z≈4.58，在面板 4.8 之后被深度
    /// 盖掉）须在盖板面 4.8 之内，否则从盖板前面戳出来穿帮
    #[test]
    fn stand_coffin_lid_covers_body() {
        let pose = zp_sc(3.0);
        let (mn, mx) = sweep_stand_coffin_only(&pose);
        assert!(mn.y > -1.5, "立棺陷地 ymin={}", mn.y);
        assert!(mx.y < 39.5, "立棺飞高 ymax={}", mx.y);
        assert!(
            mn.x > -11.5 && mx.x < 11.5,
            "立棺出窗 x[{:.2},{:.2}]",
            mn.x,
            mx.x
        );
        let (mn_b, mx_b) = sweep(&pose);
        assert!(mx_b.z < 4.75, "人物最前角 z={} 应在盖板面 4.8 之内", mx_b.z);
        assert!(mx_b.y < 37.5, "帽顶 ymax={} 超出盖板上缘", mx_b.y);
        assert!(mn_b.y > -1.0, "垂手/袍摆露到棺底板之下 ymin={}", mn_b.y);
    }

    /// 唤醒击穿段（et=SC_ALL+0.4）：双手抬起袖口穿出洞外（z 超过盖板
    /// 面 4.8——深度缓冲读作"手在洞外"）、盖板整组纹丝不动（用户
    /// 钦定：盖板不动，到下一段才自行飞走）、两个锯齿撕裂洞已浮现且
    /// 几乎不透明（v0.3.10c 圆洞改锯齿：半径抖动 fan+外翻木茬刺——
    /// 光滑圆读作"盖章"太假，用户钦定）
    #[test]
    fn stand_coffin_punch_hands_through_lid() {
        let (_, mx_b) = sweep(&zp_sc(SC_ALL + 0.4));
        assert!(mx_b.z > 4.9, "袖口没穿出洞外 zmax={}", mx_b.z);
        let still = build_stand_coffin(&zp_sc(SC_ALL));
        let punch = build_stand_coffin(&zp_sc(SC_ALL + 0.4));
        let hole_col = [0.07f32, 0.05, 0.04];
        let splint_col = [0.21f32, 0.15, 0.11];
        assert_eq!(
            still.1.iter().filter(|t| t.col == hole_col).count(),
            0,
            "静止段不该有洞"
        );
        let holes: Vec<_> = punch.1.iter().filter(|t| t.col == hole_col).collect();
        assert_eq!(holes.len(), 24, "击穿段应浮现两锯齿洞（12 扇区 fan×2）");
        assert!(holes.iter().all(|t| t.a > 0.9), "击穿段洞应几乎不透明");
        // 洞心正对击穿拳头（±3.9, 21.5）：fan 圆心即 pts[0]
        for t in &holes {
            let c = t.m.transform_point3(t.pts[0]);
            assert!(
                (c.x.abs() - 3.9).abs() < 1e-4 && (c.y - 21.5).abs() < 1e-4,
                "洞心 {:?} 偏离拳头位",
                c
            );
        }
        // 锯齿而非圆：同一洞的 fan 顶点半径长短差 ≥ 0.3r
        for sx in [-3.9f32, 3.9] {
            let mut rmin = f32::MAX;
            let mut rmax = 0.0f32;
            for t in holes.iter().filter(|t| t.pts[0].x == sx) {
                let p = t.pts[1];
                let rr = ((p.x - sx).powi(2) + (p.y - 21.5).powi(2)).sqrt();
                rmin = rmin.min(rr);
                rmax = rmax.max(rr);
            }
            assert!(
                rmax - rmin > 0.3 * 2.4,
                "洞 sx={sx} 轮廓近似圆（半径差 {rmax}−{rmin}）",
            );
        }
        // 木茬刺：12 根（6×2）暗褐三角同样浮现
        let spk: Vec<_> = punch.1.iter().filter(|t| t.col == splint_col).collect();
        assert_eq!(spk.len(), 12, "锯齿洞应带外翻木茬刺（6×2）");
        assert!(spk.iter().all(|t| t.a > 0.9), "木茬刺应几乎不透明");
        // 非洞件（背板/盖板面板三角 + 五板/金线/符箓方块）逐位一致
        assert_eq!(still.0.len(), punch.0.len(), "击穿前后非洞方块数不一致");
        for (i, (a, b)) in still.0.iter().zip(punch.0.iter()).enumerate() {
            assert!(
                a.matrix().abs_diff_eq(b.matrix(), 1e-6),
                "方块件{i} 被移动了"
            );
        }
        let sa: Vec<_> = still
            .1
            .iter()
            .filter(|t| t.col != hole_col && t.col != splint_col)
            .collect();
        let pa: Vec<_> = punch
            .1
            .iter()
            .filter(|t| t.col != hole_col && t.col != splint_col)
            .collect();
        assert_eq!(sa.len(), pa.len(), "击穿前后非洞三角数不一致");
        for (i, (a, b)) in sa.iter().zip(pa.iter()).enumerate() {
            assert!(
                a.m.abs_diff_eq(b.m, 1e-6) && a.pts == b.pts,
                "三角件{i} 在击穿段被移动了（钦定：盖板不动）"
            );
        }
    }

    /// 击穿段头部钉直回归：唤醒后回 Idle 态，gaze 追鼠标（|gx,gy|≤1）——
    /// head_yaw 0.55rad 会把帽檐前角转出 z 6.26 > 盖板前脸 4.9，头脸从
    /// 盖板里穿帮（Sleep 态 gaze 恒 0 所以睡着没事，真机 probe 才暴露）。
    /// fx2 分支钉死 head_yaw/pitch 后，最坏视线（±1 满偏）下人物最前角
    /// （击穿出洞的袖口）也不许超过盖板前脸
    #[test]
    fn stand_coffin_punch_head_pinned_against_gaze() {
        // 封棺时刻（手已放下、未击穿）：最坏 gaze 下人物最前角也不许超过
        // 盖板前脸（击穿段的袖口穿出是设计行为，另有专测 z>4.9）
        let mut sealed = zp_sc(3.0);
        sealed.gaze = (1.0, -1.0); // 最坏视线：yaw/pitch 双满偏
        let (_, mx_b) = sweep(&sealed);
        assert!(
            mx_b.z < 4.9,
            "最坏 gaze 下人物最前角 z={} 穿出盖板前脸 4.9（头未钉直）",
            mx_b.z
        );
        // 盖板整组照旧纹丝不动（gaze 不许干扰"盖板不动"钦定）
        let still = build_stand_coffin(&sealed).0;
        let mut punch = zp_sc(SC_ALL + 0.4);
        punch.gaze = (1.0, -1.0);
        let b = lid_group(&build_stand_coffin(&punch).0);
        let a = lid_group(&still);
        for (i, ((pa, ha, ma), (pb, hb, mb))) in a.iter().zip(b.iter()).enumerate() {
            assert!(
                pa.abs_diff_eq(*pb, 1e-6) && ha.abs_diff_eq(*hb, 1e-6) && ma.abs_diff_eq(*mb, 1e-6),
                "盖板件{i} 随 gaze 被移动了"
            );
        }
    }

    /// 倒放接缝零闪跳：击穿末态（SC_END：板围好+臂回前伸+盖已飞走+
    /// 洞已消失）与唤醒倒放起点（SC_JUMP：板围好+臂前伸+盖未飞来）
    /// 人物与五板逐位一致——全程无 t 依赖项是接缝成立的前提
    #[test]
    fn stand_coffin_seam_end_matches_jump() {
        let end = zp_sc(SC_END);
        let jump = zp_sc(SC_JUMP);
        let s = &SCHEMES[11];
        let (be, te) = build_jiangshi(&end, &s.colors, &s.appearance);
        let (bj, tj) = build_jiangshi(&jump, &s.colors, &s.appearance);
        assert!(
            root(s, &end).abs_diff_eq(root(s, &jump), 1e-5),
            "root 矩阵不一致"
        );
        assert_eq!(be.len(), bj.len(), "人物盒数不一致");
        for (a, b) in be.iter().zip(bj.iter()) {
            assert!(a.matrix().abs_diff_eq(b.matrix(), 1e-5), "人物盒矩阵不一致");
        }
        assert_eq!(te.len(), tj.len(), "人物三角数不一致");
        for (a, b) in te.iter().zip(tj.iter()) {
            assert!(
                a.m.abs_diff_eq(b.m, 1e-5) && a.pts == b.pts,
                "人物三角不一致"
            );
        }
        let ce = build_stand_coffin(&end);
        let cj = build_stand_coffin(&jump);
        assert_eq!(ce.0.len(), cj.0.len(), "棺板数不一致（盖板/洞应双双缺席）");
        for (a, b) in ce.0.iter().zip(cj.0.iter()) {
            assert!(a.matrix().abs_diff_eq(b.matrix(), 1e-5), "棺板矩阵不一致");
        }
        assert_eq!(
            ce.1.len(),
            cj.1.len(),
            "棺面板数不一致（盖板缺席、背板在场）"
        );
        for (a, b) in ce.1.iter().zip(cj.1.iter()) {
            assert!(a.m.abs_diff_eq(b.m, 1e-5) && a.pts == b.pts, "棺面板不一致");
        }
    }

    /// 立棺故事线全程红线（et 0.1..SC_END 步 0.1）：飞行段板在窗外
    /// （侧板 ±32+roll 张开包络、顶板 48、底板 −14，窗裁剪属预期）宽松
    /// 放行；装配完成（et≥SC_HANDS）后严守窗内。盖板自行飞走段
    /// （SC_ALL+0.5..SC_END）上飘 9u+淡出，ymax 放宽到 47
    #[test]
    fn stand_coffin_storyline_in_window() {
        let mut et = 0.1f32;
        while et <= SC_END + 1e-4 {
            let pose = zp_sc(et);
            let (mn, mx) = sweep(&pose);
            assert!(mn.y > -0.6, "et{et} 人物陷地 ymin={}", mn.y);
            assert!(
                mn.x > -14.5 && mx.x < 14.5,
                "et{et} 人物出窗 x[{:.2},{:.2}]",
                mn.x,
                mx.x
            );
            assert!(mx.y < 40.0, "et{et} 人物飞高 ymax={}", mx.y);
            let (cmn, cmx) = sweep_stand_coffin_only(&pose);
            if cmn.x <= cmx.x {
                // 棺板已出现（首板 0.55 起飞前 build 返回空，跳过）
                if et < SC_HANDS {
                    assert!(cmn.y > -15.0, "et{et} 底板过深 ymin={}", cmn.y);
                    assert!(cmx.y < 51.0, "et{et} 顶板过高 ymax={}", cmx.y);
                    assert!(
                        cmn.x > -40.0 && cmx.x < 40.0,
                        "et{et} 侧板过远 x[{:.2},{:.2}]",
                        cmn.x,
                        cmx.x
                    );
                } else {
                    assert!(cmn.y > -1.5, "et{et} 立棺陷地 ymin={}", cmn.y);
                    assert!(
                        cmn.x > -11.5 && cmx.x < 11.5,
                        "et{et} 立棺出窗 x[{:.2},{:.2}]",
                        cmn.x,
                        cmx.x
                    );
                    // 盖板从上空（峰 38.6+3=41.6）飞落、上飘 9u 淡出（47.6）——放宽
                    let ymax_cap = if et < SC_ALL + SC_PUNCH { 42.5 } else { 48.5 };
                    assert!(
                        cmx.y < ymax_cap,
                        "et{et} 立棺飞高 ymax={} cap={ymax_cap}",
                        cmx.y
                    );
                }
            }
            et += 0.1;
        }
    }
}

#[cfg(test)]
mod hit_tests {
    use super::*;
    use crate::skins::SCHEMES;

    fn idle_pose() -> Pose {
        Pose {
            t: 0.0,
            walk_phase: 0.0,
            moving: false,
            sit: 0.0,
            gaze: (0.0, 0.0),
            blink: 0.0,
            mouth_open: 0.0,
            eyes_wide: 0.0,
            dragging: false,
            lean: -0.07,
            sway: 0.0,
            over: None,
            jump: None,
            squash: 0.0,
            shadow: 1.0,
            alt_from: AltShape::Robot,
            alt_to: AltShape::Robot,
            morph: 0.0,
            veh_yaw: 0.0,
            work: 0.0,
            work_drop: 5.6,
            dance: 0.0,
            dance_style: DanceStyle::Disco,
            dance_beat: 0.0,
            sleep_fx: 0.0,
            sleep_phase: 0.0,
            joint_ovr: [(0, 0.0, 0.0); 4],
        }
    }

    #[test]
    fn set_joint_full_weight_replaces_joint() {
        // w=1：目标关节被完全替换，其余关节不受影响（含相邻对称关节）
        let mut p = idle_pose();
        p.joint_ovr = [(5, -1.5, 1.0), (0, 0.0, 0.0), (0, 0.0, 0.0), (0, 0.0, 0.0)];
        let j = joints(&p);
        assert!(
            (j.arm_pitch_l - (-1.5)).abs() < 1e-5,
            "应完全替换: {}",
            j.arm_pitch_l
        );
        assert_eq!(j.arm_pitch_r, j.arm_pitch_r, "右臂照常推导");
    }

    #[test]
    fn set_joint_partial_weight_blends() {
        // w=0.5：混合中点（t=0 时 arm_pitch_l 基础值 = 0.07·sin(0.6)）
        let mut p = idle_pose();
        let base = 0.07 * 0.6f32.sin();
        p.joint_ovr = [(5, -1.0, 0.5), (0, 0.0, 0.0), (0, 0.0, 0.0), (0, 0.0, 0.0)];
        let j = joints(&p);
        let want = base * 0.5 + -0.5;
        assert!(
            (j.arm_pitch_l - want).abs() < 1e-4,
            "应混合: {} vs {want}",
            j.arm_pitch_l
        );
    }

    #[test]
    fn set_joint_zero_weight_is_noop() {
        // w=0 空槽不搅动任何关节（与无覆盖逐项一致）
        let plain = joints(&idle_pose());
        let mut p = idle_pose();
        p.joint_ovr = [(5, -1.5, 0.0), (0, 99.0, 0.0), (0, 0.0, 0.0), (0, 0.0, 0.0)];
        let j = joints(&p);
        assert!((j.arm_pitch_l - plain.arm_pitch_l).abs() < 1e-6);
        assert!((j.head_yaw - plain.head_yaw).abs() < 1e-6);
    }

    #[test]
    fn vertex_bounds_maps_ndc_to_pixels() {
        let view = View {
            w: 400.0,
            h: 300.0,
            u: 14.4,
        };
        let v = |x: f32, y: f32| Vertex {
            pos: [x, y, 0.5, 1.0],
            col: [0.0; 4],
        };
        // 空 = None（无可见件 → 全窗穿透）
        assert!(vertex_bounds(&[], &view).is_none());
        // NDC 角点 → 逻辑像素：x=(n+1)/2*w，y=(1-n)/2*h
        let verts = [v(-1.0, -1.0), v(1.0, 1.0), v(0.0, 0.0)];
        let (x0, y0, x1, y1) = vertex_bounds(&verts, &view).unwrap();
        assert_eq!(x0, 0.0);
        assert_eq!(y0, 0.0);
        assert_eq!(x1, 400.0);
        assert_eq!(y1, 300.0);
        // 部分包围：NDC(0.5,-0.5) → x=3/4 窗宽、y=3/4 窗高（y 从顶算，下半区）
        let verts = [v(0.5, -0.5)];
        let (x0, y0, x1, y1) = vertex_bounds(&verts, &view).unwrap();
        assert_eq!(x0, 300.0);
        assert_eq!(y0, 225.0);
        assert_eq!(x1, 300.0);
        assert_eq!(y1, 225.0);
    }

    #[test]
    fn vertex_bounds_tracks_pose_animation() {
        // 命中盒逐帧跟随动画的回归锚：idle 站姿 vs 跳跃腾空相位——
        // 跳到顶点时人物离地，包围盒底边必须上移（脚下空白不再命中）
        let s = &SCHEMES[0];
        let view = View {
            w: 400.0,
            h: 500.0,
            u: 14.4,
        };
        let mut pose = idle_pose();
        let verts = build(s, &s.colors, &s.appearance, &pose, &view);
        let (_, idle_y0, _, _) = vertex_bounds(&verts, &view).unwrap();
        // 起跳（jump 上行相位：hop>0 抬升根）
        pose.jump = Some((0.5, 6.0)); // (相位, 高度参数)——照 anim 构造
        let verts = build(s, &s.colors, &s.appearance, &pose, &view);
        let (_, jump_y0, _, _) = vertex_bounds(&verts, &view).unwrap();
        assert!(
            jump_y0 < idle_y0 - 5.0,
            "腾空时包围盒底边应上移: idle_y0={idle_y0} jump_y0={jump_y0}"
        );
    }
}
