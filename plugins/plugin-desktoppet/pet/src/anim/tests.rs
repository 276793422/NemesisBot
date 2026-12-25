//! anim.rs 的测试模块（自 pet3 原码内联测试块迁出：仓库纪律要求测试代码放独立文件）。
//! 测试代码逐字节保留，只换了文件位置。
//! 文件级 use super::*：内层测试模块写的是 use super::*（super 指本文件模块），本层先把父模块的名字引进来，内层才能经本层拿到。
use super::*;

#[cfg(test)]
mod multimon_tests {
    use super::*;

    /// 双屏动画：主屏 [0,0,1920,1080] + 副屏 [1920,0,1920,1080]（等 DPI 拼接），
    /// 当前屏=主屏，窗口逻辑 260x380。
    fn two_mon() -> Anim {
        let mut a = Anim::new();
        a.set_view(260.0, 380.0);
        a.set_monitor(0.0, 0.0, 1920.0, 1080.0);
        a.set_monitors(vec![
            (0.0, 0.0, 1920.0, 1080.0),
            (1920.0, 0.0, 1920.0, 1080.0),
        ]);
        a
    }

    /// 双屏 eff 矩形（窗半宽 130 → x0=132/x1=1788；y0=382/y1=1078）
    const EFF_A: (f32, f32, f32, f32) = (132.0, 382.0, 1788.0, 1078.0);
    const EFF_B: (f32, f32, f32, f32) = (2052.0, 382.0, 3688.0, 1078.0);

    fn in_rect(x: f32, y: f32, r: (f32, f32, f32, f32)) -> bool {
        x >= r.0 && x <= r.2 && y >= r.1 && y <= r.3
    }

    #[test]
    fn mon_index_of_containment_and_tie() {
        let a = two_mon();
        assert_eq!(a.mon_index_of(960.0, 540.0), Some(0));
        assert_eq!(a.mon_index_of(1919.9, 540.0), Some(0));
        assert_eq!(a.mon_index_of(1920.0, 540.0), Some(1));
        assert_eq!(a.mon_index_of(-1.0, 540.0), None);
        assert_eq!(a.mon_index_of(3840.0, 540.0), None); // 右边界外
                                                         // 重叠屏并列 → 最小下标
        let mut b = two_mon();
        b.set_monitors(vec![
            (0.0, 0.0, 1000.0, 1000.0),
            (500.0, 0.0, 1000.0, 1000.0),
        ]);
        assert_eq!(b.mon_index_of(750.0, 500.0), Some(0));
    }

    #[test]
    fn clamp_to_any_monitor_inside_passthrough() {
        let a = two_mon();
        assert_eq!(a.clamp_to_any_monitor(960.0, 700.0), (960.0, 700.0));
        assert_eq!(a.clamp_to_any_monitor(3000.0, 700.0), (3000.0, 700.0)); // 副屏内
    }

    #[test]
    fn clamp_to_any_monitor_nearest_snap() {
        let a = two_mon();
        // 主屏下方 → y 吸附 eff 底边
        assert_eq!(a.clamp_to_any_monitor(960.0, 1200.0), (960.0, 1078.0));
        // 两屏 eff 间隙（1788..2052）：中点等距 → 取最小下标（主屏）
        assert_eq!(a.clamp_to_any_monitor(1920.0, 700.0), (1788.0, 700.0));
        // 偏副屏侧 → 吸附副屏 eff 左缘
        assert_eq!(a.clamp_to_any_monitor(2000.0, 700.0), (2052.0, 700.0));
    }

    #[test]
    fn clamp_single_monitor_equals_eff_bounds() {
        // 单屏/未注入时 clamp_to_any_monitor ≡ 旧 eff_bounds 钳制（回归安全网）
        let mut a = Anim::new();
        a.set_view(260.0, 380.0);
        a.set_monitor(0.0, 0.0, 1920.0, 1080.0);
        let (x0, y0, x1, y1) = a.eff_bounds();
        for (x, y) in [
            (500.0, 700.0),
            (-500.0, 0.0),
            (99999.0, 99999.0),
            (0.0, 0.0),
        ] {
            let got = a.clamp_to_any_monitor(x, y);
            let want = (x.clamp(x0, x1), y.clamp(y0, y1));
            assert_eq!(got, want, "点 ({x},{y}) 应与旧钳制逐点一致");
        }
    }

    #[test]
    fn walk_to_cross_screen_allowed_without_roam() {
        let mut a = two_mon();
        a.walk_to(3000.0, 700.0); // 副屏内目标，不被钳回主屏
        assert_eq!(a.state, PetState::Walk);
        assert_eq!(a.target, (3000.0, 700.0));
    }

    #[test]
    fn walk_to_roam_area_regression() {
        // conformance 同款：roam_area=[0,0,300,800] 时 walk_to(1500,0) 钳进范围
        let mut a = two_mon();
        a.set_roam_area(Some((0.0, 0.0, 300.0, 800.0)));
        a.walk_to(1500.0, 0.0);
        assert!((a.target.0 - 300.0).abs() < 1e-4, "target.x={}", a.target.0);
        assert!((a.target.1 - 382.0).abs() < 1e-4); // y 钳进 eff 上缘（窗高占位）
    }

    #[test]
    fn pick_target_covers_all_monitors() {
        let mut a = two_mon();
        let mut n_a = 0;
        let mut n_b = 0;
        for _ in 0..120 {
            a.pick_target();
            assert!(
                in_rect(a.target.0, a.target.1, EFF_A) || in_rect(a.target.0, a.target.1, EFF_B),
                "target 落在屏外: {:?}",
                a.target
            );
            if in_rect(a.target.0, a.target.1, EFF_A) {
                n_a += 1;
            } else {
                n_b += 1;
            }
        }
        assert!(n_a > 0 && n_b > 0, "两屏均应被选中: a={n_a} b={n_b}");
    }

    #[test]
    fn degenerate_small_monitor_no_panic() {
        // 插上一块比窗还小的屏（eff 倒置 x0>x1）：取点跳过、钳制取中点，绝不 panic
        let mut a = two_mon();
        a.set_monitors(vec![
            (0.0, 0.0, 1920.0, 1080.0),
            (1920.0, 0.0, 1920.0, 1080.0),
            (100.0, 100.0, 200.0, 300.0),
        ]);
        for _ in 0..40 {
            a.pick_target();
            let _ = a.clamp_to_any_monitor(a.target.0, a.target.1);
        }
        let (x, y) = a.clamp_to_any_monitor(150.0, 200.0); // 小屏内部（eff 倒置区）
        assert!(x.is_finite() && y.is_finite(), "倒置矩形钳制应退化取中点");
    }

    #[test]
    fn rebasis_preserves_physical_position() {
        let mut a = two_mon();
        a.set_pos((2560.0, 900.0));
        a.rebasis(1.5, 1.0);
        assert!((a.pos.0 - 3840.0).abs() < 1e-3 && (a.pos.1 - 1350.0).abs() < 1e-3);
        // 往返恒等（f32 有余差，用宽松容差）
        a.rebasis(1.0, 1.5);
        assert!((a.pos.0 - 2560.0).abs() < 1e-2 && (a.pos.1 - 900.0).abs() < 1e-2);
        // 同 scale no-op
        a.rebasis(1.5, 1.5);
        assert!((a.pos.0 - 2560.0).abs() < 1e-2);
    }

    #[test]
    fn rebasis_noop_during_drag() {
        let mut a = two_mon();
        a.state = PetState::Drag;
        a.set_pos((100.0, 100.0));
        a.rebasis(1.0, 2.0);
        assert_eq!(a.pos, (100.0, 100.0));
    }

    #[test]
    fn set_view_no_yank_when_on_other_screen() {
        let mut a = two_mon();
        // 人在副屏水平域：切 view 不得沿 y 拽人（mon_origin 仍指主屏）
        a.set_pos((3000.0, 700.0));
        a.set_view(260.0, 380.0);
        assert_eq!(a.pos.1, 700.0);
        // 人在当前屏域：防露头钳制恢复生效（mon_origin.1 + h，无 +2 边距）
        a.set_pos((500.0, 100.0));
        a.set_view(260.0, 380.0);
        assert!((a.pos.1 - 380.0).abs() < 1e-4);
    }

    #[test]
    fn clamp_to_nearest_after_unplug() {
        let mut a = two_mon();
        a.set_pos((3000.0, 700.0)); // 原在副屏
        a.set_monitors(vec![(0.0, 0.0, 1920.0, 1080.0)]); // 副屏被拔
        a.clamp_to_nearest_monitor();
        assert!(
            in_rect(a.pos.0, a.pos.1, EFF_A),
            "拔屏后 pos 应拉回存活屏: {:?}",
            a.pos
        );
    }

    #[test]
    fn eff_rects_empty_when_roam_area() {
        let mut a = two_mon();
        assert_eq!(a.monitors_eff_rects().len(), 2);
        a.set_roam_area(Some((0.0, 0.0, 300.0, 800.0)));
        assert!(a.monitors_eff_rects().is_empty()); // 限定范围=禁跨屏
        let b = Anim::new(); // 未注入 monitors
        assert!(b.monitors_eff_rects().is_empty());
    }
}

/// 睡眠状态机行为锁定（睡中移动缺陷修复批回归，pet3 原码基底重施）：
/// 1. 躺棺入睡钉钟——超长睡眠故事钟停在 CX_ALL，唤醒收场恒 ~1.8s；
/// 2. 内建打盹按时自醒（idle_in 递减），且唤醒清 Zzz 气泡；
/// 3. 退场尾巴中掷骰挂起（合盖棺材不走路）；
/// 4. 睡眠/退场尾巴中 walk_to / apply_move_step 拒移动。
#[cfg(test)]
mod sleep_gate_tests {
    use super::*;

    fn drive(pet: &mut Anim, secs: f32, step: f32) {
        let mut t = 0.0;
        while t < secs {
            pet.update(step);
            t += step;
        }
    }

    /// 躺棺钉钟：睡 40 分钟故事钟必须停在 CX_ALL（不钉则钟=2400s，唤醒倒放
    /// 0.49×T≈20 分钟——合盖棺材满屏跑的根因）。
    #[test]
    fn coffin_sleep_clock_capped_at_story_end() {
        let mut pet = Anim::new();
        pet.sleep_for(40.0 * 60.0 * 1000.0, Some(1));
        assert_eq!(pet.state, PetState::Sleep);
        drive(&mut pet, 5.0, 0.05);
        let (fx, clock) = pet.sleep_info();
        assert_eq!(fx, 1.0);
        let cap = crate::actions::CX_ALL;
        assert!(
            (clock - cap).abs() < 1e-4,
            "故事钟应钉在 CX_ALL={cap}，实际 {clock}"
        );
    }

    /// 内建打盹按时自醒：sleep_for(1s) 后驱动 1.2s，应回到 Idle（掷骰打盹
    /// 没有引擎步骤钟，全靠 idle_in 递减自醒——此前永不自醒）。
    #[test]
    fn builtin_nap_wakes_up_on_time() {
        let mut pet = Anim::new();
        pet.sleep_for(1000.0, None);
        assert_eq!(pet.state, PetState::Sleep);
        drive(&mut pet, 1.5, 0.05);
        assert_eq!(pet.state, PetState::Idle, "1s 打盹应已自醒");
        // 自醒后气泡收走（呼噜气泡是睡姿的一部分）
        assert!(pet.bubble.is_none(), "唤醒应清 Zzz 气泡");
    }

    /// 自醒后进退场尾巴（躺棺倒放），尾巴收完才允许掷骰。
    #[test]
    fn nap_wake_tail_gates_idle_rolls() {
        let mut pet = Anim::new();
        pet.sleep_for(4000.0, Some(1)); // 躺棺 4s
        drive(&mut pet, 4.2, 0.05); // 睡满自醒（idle_in 递减）
        assert_eq!(pet.state, PetState::Idle);
        assert!(pet.sleeping_tail(), "自醒后应处于退场尾巴");
        // 尾巴中 idle_in 到期也不掷骰：直接把 idle_in 归 0，推进中不得变 Walk/Sleep
        pet.idle_in = 0.0;
        drive(&mut pet, 0.5, 0.05);
        assert_eq!(pet.state, PetState::Idle, "尾巴中掷骰必须挂起");
        // 收场完毕（倒放 1.8s）后再推进，掷骰放行（结果不定，只验门已开）
        drive(&mut pet, 2.5, 0.05);
        assert!(!pet.sleeping_tail(), "钉钟后收场应已结束");
    }

    /// 睡眠/尾巴态 walk_to 拒绝开走（手动命令在睡眠/收场中到达时不得带着
    /// 棺材走路，也不得经唤醒分支立即开走）。
    #[test]
    fn walk_to_rejected_while_sleeping_and_tail() {
        let mut pet = Anim::new();
        pet.sleep_for(4000.0, Some(1));
        let at = pet.pos;
        pet.walk_to(100.0, 50.0); // 睡眠中
        assert_eq!(pet.pos, at, "睡眠中 walk_to 不得移动");
        assert_eq!(pet.state, PetState::Sleep, "睡眠中 walk_to 不得唤醒");
        drive(&mut pet, 4.5, 0.05); // 睡满自醒进尾巴
        assert!(pet.sleeping_tail());
        pet.walk_to(100.0, 50.0); // 尾巴中
        assert_ne!(pet.state, PetState::Walk, "尾巴中 walk_to 不得进入 Walk");
    }

    /// 睡眠/尾巴中 apply_move_step 拒位移（引擎 MoveStep 步骤的纵深防御）。
    #[test]
    fn move_step_rejected_while_sleeping_and_tail() {
        let mut pet = Anim::new();
        pet.sleep_for(4000.0, Some(1));
        let at = pet.pos;
        pet.apply_move_step(30.0, 30.0);
        assert_eq!(pet.pos, at, "睡眠中位移必须被拒");
        drive(&mut pet, 4.5, 0.05);
        assert!(pet.sleeping_tail());
        pet.apply_move_step(30.0, 30.0);
        assert_eq!(pet.pos, at, "退场尾巴中位移必须被拒");
    }

    /// 钉钟后收场时长有界：躺棺唤醒后 ~1.8s（±步长余量）尾巴必须收完。
    #[test]
    fn coffin_wake_tail_finite() {
        let mut pet = Anim::new();
        pet.sleep_for(6000.0, Some(1));
        drive(&mut pet, 6.2, 0.05); // 睡满自醒（钉钟后睡眠时长不影响收场长度）
        assert!(pet.sleeping_tail(), "自醒后应处于退场尾巴");
        drive(&mut pet, 3.0, 0.05); // 倒放收场预算 3s > 1.8s
        assert!(!pet.sleeping_tail(), "钉钟后收场必须 ~1.8s 内结束");
        assert_eq!(pet.sleep_info().1, 0.0, "收场完故事钟归零");
    }
}

/// 范围钳制总函数性（BUG-20261224-017）：roam_area 与当前屏不相交 / 含非有限
/// 分量 / 负尺寸 / 屏比窗窄时，「屏幕 ∩ 步行范围」必须恒为有限且有序的矩形
/// （x0<=x1、y0<=y1）；walk_to / apply_move_step / pick_target /
/// clamp_to_monitor 不得 panic——f32::clamp 对 min>max 有断言，会连 UI 线程
/// （整个桌宠进程）一起炸掉。
#[cfg(test)]
mod roam_total_tests {
    use super::*;
    use std::panic::{catch_unwind, AssertUnwindSafe};

    /// 主屏 eff 矩形（窗 260x380：x0=132/x1=1788；y0=382/y1=1078）
    const EFF: (f32, f32, f32, f32) = (132.0, 382.0, 1788.0, 1078.0);

    fn mk() -> Anim {
        let mut a = Anim::new();
        a.set_view(260.0, 380.0);
        a.set_monitor(0.0, 0.0, 1920.0, 1080.0);
        a.set_monitors(vec![
            (0.0, 0.0, 1920.0, 1080.0),
            (1920.0, 0.0, 1920.0, 1080.0),
        ]);
        a
    }

    fn within(x: f32, y: f32, r: (f32, f32, f32, f32)) -> bool {
        x >= r.0 && x <= r.2 && y >= r.1 && y <= r.3
    }

    fn fin_ord(r: (f32, f32, f32, f32), what: &str) {
        let (x0, y0, x1, y1) = r;
        assert!(
            x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite(),
            "{what}: 矩形含非有限分量 {r:?}"
        );
        assert!(x0 <= x1 && y0 <= y1, "{what}: 矩形倒置 {r:?}");
    }

    fn pmsg(p: Box<dyn std::any::Any + Send>) -> String {
        if let Some(s) = p.downcast_ref::<String>() {
            s.clone()
        } else if let Some(s) = p.downcast_ref::<&str>() {
            (*s).to_string()
        } else {
            "非字符串 panic 载荷".into()
        }
    }

    /// 退化漫游范围样本（名称，x,y,w,h）
    type RoamSample = (&'static str, (f32, f32, f32, f32));
    fn degenerate_roams() -> Vec<RoamSample> {
        vec![
            ("副屏整屏", (1920.0, 0.0, 1920.0, 1080.0)),
            ("左侧屏外", (-2000.0, 500.0, 1900.0, 300.0)),
            ("右侧屏外", (3000.0, 500.0, 500.0, 300.0)),
            ("上方屏外", (500.0, -500.0, 300.0, 400.0)),
            ("下方屏外", (500.0, 2000.0, 300.0, 400.0)),
            ("负尺寸", (500.0, 500.0, -200.0, -100.0)),
            ("x=+inf", (f32::INFINITY, 0.0, 800.0, 600.0)),
            ("x=-inf", (f32::NEG_INFINITY, 0.0, 800.0, 600.0)),
            ("y=+inf", (0.0, f32::INFINITY, 800.0, 600.0)),
            ("y=-inf", (0.0, f32::NEG_INFINITY, 800.0, 600.0)),
            ("w=+inf", (0.0, 0.0, f32::INFINITY, 600.0)),
            ("w=-inf", (0.0, 0.0, f32::NEG_INFINITY, 600.0)),
            ("h=+inf", (0.0, 0.0, 800.0, f32::INFINITY)),
            ("h=-inf", (0.0, 0.0, 800.0, f32::NEG_INFINITY)),
            ("x=NaN", (f32::NAN, 0.0, 800.0, 600.0)),
            ("w=NaN", (0.0, 0.0, f32::NAN, 600.0)),
            (
                "全非有限",
                (f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::NAN),
            ),
        ]
    }

    /// 逐样本：活动矩形有序有限且落在当前屏内；walk_to / apply_move_step /
    /// pick_target 不 panic，落点恒在当前屏 eff 矩形内。
    #[test]
    fn degenerate_roam_area_never_panics_and_stays_on_screen() {
        for (name, r) in degenerate_roams() {
            let mut a = mk();
            a.set_pos((960.0, 700.0));
            a.set_roam_area(Some(r));
            let rect = a.roam_rect();
            fin_ord(rect, &format!("{name}: roam_rect"));
            assert!(
                within(rect.0, rect.1, EFF) && within(rect.2, rect.3, EFF),
                "{name}: 活动矩形必须落在当前屏内 {rect:?}"
            );

            let mut b = mk();
            b.set_roam_area(Some(r));
            for (x, y) in [(960.0, 700.0), (-5.0, 5000.0)] {
                let got = catch_unwind(AssertUnwindSafe(|| b.walk_to(x, y)));
                assert!(
                    got.is_ok(),
                    "{name}: walk_to({x},{y}) panic: {}",
                    got.err().map(pmsg).unwrap_or_default()
                );
                assert!(
                    b.target.0.is_finite() && b.target.1.is_finite(),
                    "{name}: walk_to 目标非有限 {:?}",
                    b.target
                );
                assert!(
                    within(b.target.0, b.target.1, EFF),
                    "{name}: walk_to 目标落在屏外 {:?}",
                    b.target
                );
            }

            let mut c = mk();
            c.set_roam_area(Some(r));
            c.set_pos((960.0, 700.0));
            for (dx, dy) in [
                (30.0, 0.0),
                (-30.0, 0.0),
                (0.0, 30.0),
                (0.0, -30.0),
                (200.0, -150.0),
                (1e37, -1e37),
            ] {
                let got = catch_unwind(AssertUnwindSafe(|| c.apply_move_step(dx, dy)));
                assert!(
                    got.is_ok(),
                    "{name}: apply_move_step({dx},{dy}) panic: {}",
                    got.err().map(pmsg).unwrap_or_default()
                );
                assert!(
                    c.pos.0.is_finite() && c.pos.1.is_finite(),
                    "{name}: 位移后 pos 非有限 {:?}",
                    c.pos
                );
                assert!(
                    within(c.pos.0, c.pos.1, EFF),
                    "{name}: 位移后落在屏外 {:?}",
                    c.pos
                );
            }

            let mut d = mk();
            d.set_roam_area(Some(r));
            for _ in 0..60 {
                let got = catch_unwind(AssertUnwindSafe(|| d.pick_target()));
                assert!(
                    got.is_ok(),
                    "{name}: pick_target panic: {}",
                    got.err().map(pmsg).unwrap_or_default()
                );
                assert!(
                    within(d.target.0, d.target.1, EFF),
                    "{name}: 自主散步点落在屏外 {:?}",
                    d.target
                );
            }
        }
    }

    /// 语义钉：范围与当前屏不相交时，不相交的轴钉在离范围最近的屏幕边，
    /// 相交的轴照常取交集——人走不进范围，也不被放养到全屏（静默解除限定），
    /// 更不被倒置 clamp 炸掉。
    #[test]
    fn roam_area_disjoint_axis_pins_to_nearest_screen_edge() {
        // 右侧屏外（副屏整屏）：x 钉右 eff 边 1788，y 照常
        let mut a = mk();
        a.set_pos((960.0, 700.0));
        a.set_roam_area(Some((1920.0, 0.0, 1920.0, 1080.0)));
        assert_eq!(a.roam_rect(), (1788.0, 382.0, 1788.0, 1078.0));
        a.walk_to(960.0, 700.0);
        assert_eq!(a.target, (1788.0, 700.0));
        a.apply_move_step(-30.0, 0.0);
        assert_eq!(a.pos, (1788.0, 700.0), "位移钳进钉边矩形");

        // 左侧屏外 → 钉左 eff 边
        let mut b = mk();
        b.set_roam_area(Some((-1920.0, 0.0, 1900.0, 1080.0)));
        b.walk_to(960.0, 500.0);
        assert_eq!(b.target, (132.0, 500.0));

        // 上方屏外 → 钉 eff 上缘
        let mut c = mk();
        c.set_roam_area(Some((500.0, -500.0, 300.0, 400.0)));
        c.walk_to(600.0, 700.0);
        assert_eq!(c.target, (600.0, 382.0));

        // 下方屏外 → 钉 eff 底边
        let mut d = mk();
        d.set_roam_area(Some((500.0, 2000.0, 300.0, 400.0)));
        d.walk_to(600.0, 700.0);
        assert_eq!(d.target, (600.0, 1078.0));

        // 部分相交：x 照常取交集，y 不相交钉上缘
        let mut e = mk();
        e.set_roam_area(Some((500.0, -500.0, 300.0, 1000.0)));
        assert_eq!(e.roam_rect(), (500.0, 382.0, 800.0, 500.0));

        // 负尺寸先归一再求交（归一后 x∈[300,500]、y∈[400,500]）
        let mut f = mk();
        f.set_roam_area(Some((500.0, 500.0, -200.0, -100.0)));
        assert_eq!(f.roam_rect(), (300.0, 400.0, 500.0, 500.0));

        // 无 roam 的窄屏（eff 倒置）：退化为中点，不再倒置
        let mut g = mk();
        g.set_monitor(0.0, 0.0, 200.0, 300.0);
        let r = g.roam_rect();
        fin_ord(r, "窄屏无 roam");
    }

    /// 钉成一点/极窄的活动矩形：自主散步点也必须落在矩形内（原式
    /// `x0+4+rnd(max(1))` 在宽度 <8 的矩形里会取到矩形外——矩形钉在屏幕边
    /// 时就是取到屏幕外）。
    #[test]
    fn pick_target_stays_inside_pinned_or_tiny_rect() {
        let mut a = mk();
        a.set_roam_area(Some((1920.0, 0.0, 1920.0, 1080.0))); // x 钉在 1788
        for _ in 0..80 {
            a.pick_target();
            assert_eq!(a.target.0, 1788.0, "x 轴钉死为一点 {:?}", a.target);
            assert!(
                a.target.1 >= 382.0 && a.target.1 <= 1078.0,
                "{:?}",
                a.target
            );
        }
        let mut b = mk();
        b.set_roam_area(Some((600.0, 600.0, 3.0, 3.0))); // 3x3：不足以留边
        for _ in 0..40 {
            b.pick_target();
            assert!(
                within(b.target.0, b.target.1, (600.0, 600.0, 603.0, 603.0)),
                "极窄矩形取点越界 {:?}",
                b.target
            );
        }
    }

    /// 屏比窗窄（当前屏 eff 区间倒置）：clamp_to_monitor 取中点不 panic
    /// （放手/切屏钳制路径；clamp_to_any_monitor 已防同形，本位点漏防——
    /// 同文件形态不一致），walk_to / apply_move_step / pick_target 同样安全。
    #[test]
    fn screen_narrower_than_window_never_panics() {
        let mut a = mk();
        a.set_monitor(0.0, 0.0, 200.0, 300.0); // 宽 200 < 窗宽 260
        a.set_pos((5000.0, -5000.0));
        let got = catch_unwind(AssertUnwindSafe(|| a.clamp_to_monitor()));
        assert!(
            got.is_ok(),
            "clamp_to_monitor panic: {}",
            got.err().map(pmsg).unwrap_or_default()
        );
        assert_eq!(a.pos, (100.0, 0.0), "倒置轴取中点，其余轴照常钳");

        for r in [
            None,
            Some((0.0, 0.0, 100.0, 100.0)),
            Some((5000.0, 5000.0, 10.0, 10.0)),
        ] {
            let mut b = mk();
            b.set_monitor(0.0, 0.0, 200.0, 300.0);
            b.set_roam_area(r);
            let rect = b.roam_rect();
            fin_ord(rect, "窄屏");
            let got = catch_unwind(AssertUnwindSafe(|| {
                b.walk_to(100.0, 100.0);
                b.apply_move_step(30.0, 30.0);
                for _ in 0..20 {
                    b.pick_target();
                }
            }));
            assert!(
                got.is_ok(),
                "窄屏 roam={r:?} panic: {}",
                got.err().map(pmsg).unwrap_or_default()
            );
        }
    }
}
