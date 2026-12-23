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
