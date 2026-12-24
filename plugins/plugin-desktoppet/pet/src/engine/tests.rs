//! engine.rs 的测试模块（内联迁出：仓库纪律要求测试代码放独立文件）。
//! 测试代码逐字节保留，只换了文件位置。
//! 文件级 use super::*：内层测试模块写的是 use super::*（super 指本文件模块），本层先把父模块的名字引进来，内层才能经本层拿到。
use super::*;

#[cfg(test)]
mod sleep_gate_tests {
    //! 唤醒收场门控：Sleep 步骤睡满≠完成——须真醒（自动补发 Wake）+
    //! 退场倒放收毕，后续实例/步骤才放行。anim 信号由测试直接回填模拟。

    use super::*;

    /// 驱动一帧并收效果
    fn frame(e: &mut Engine, dt: f32) -> Vec<Effect> {
        e.update(dt)
    }

    fn effect_name(e: &Effect) -> &'static str {
        match e {
            Effect::Sleep { .. } => "sleep",
            Effect::Wake => "wake",
            Effect::WalkTo { .. } => "walk_to",
            Effect::MoveStep { .. } => "move_step",
            Effect::SetJoint { .. } => "set_joint",
            _ => "other",
        }
    }

    #[test]
    fn sleep_gates_next_queued_instance() {
        let mut e = Engine::new();
        e.enqueue(vec![Step::Sleep {
            dur_ms: 300.0,
            style: None,
        }]);
        e.enqueue(vec![Step::WalkTo { x: 100.0, y: 50.0 }]);

        // 睡满前：只有 sleep 效果
        let mut names = Vec::new();
        for _ in 0..3 {
            for ef in frame(&mut e, 0.1) {
                names.push(effect_name(&ef));
            }
        }
        assert!(names.contains(&"sleep"), "应有 sleep 效果: {names:?}");
        assert!(
            !names.contains(&"walk_to"),
            "睡满前 walk 不该出现: {names:?}"
        );

        // 睡满（第 4 帧 300ms 耗尽）→ after_sleep 门控；喂"还在睡"→ 补发 Wake、walk 不放行
        e.anim_sleeping = true;
        let mut wake_count = 0;
        for _ in 0..5 {
            for ef in frame(&mut e, 0.1) {
                if effect_name(&ef) == "wake" {
                    wake_count += 1;
                }
            }
        }
        assert_eq!(wake_count, 1, "睡眠中应恰发一次 Wake: {wake_count}");

        // 醒了但退场倒放中 → 仍不放行、不再重复发 Wake
        e.anim_sleeping = false;
        e.tail_busy = true;
        for _ in 0..5 {
            let effects = frame(&mut e, 0.1);
            assert!(
                !effects.iter().any(|ef| effect_name(ef) == "walk_to"),
                "倒放中 walk 不该出现"
            );
            assert!(
                !effects.iter().any(|ef| effect_name(ef) == "wake"),
                "收场中不该重复发 Wake"
            );
        }

        // 收场完毕 → walk 放行
        e.tail_busy = false;
        let effects = frame(&mut e, 0.1);
        assert!(
            effects.iter().any(|ef| effect_name(ef) == "walk_to"),
            "收场完毕 walk 应放行"
        );
    }

    #[test]
    fn composite_sleep_waits_before_next_step() {
        // 同一实例内 [Sleep, WalkTo]：睡满后也要过收场门，walk_to 才进时间线
        let mut e = Engine::new();
        e.enqueue(vec![
            Step::Sleep {
                dur_ms: 200.0,
                style: None,
            },
            Step::WalkTo { x: 9.0, y: 9.0 },
        ]);
        let mut seen_walk = false;
        for i in 0..2 {
            let _ = i;
            for ef in frame(&mut e, 0.1) {
                if effect_name(&ef) == "walk_to" {
                    seen_walk = true; // anim_sleeping 未喂=true：门控默认放行前的睡满窗口
                }
            }
        }
        // 200ms 睡满恰在第 2 帧边界：之后仍在睡 → 不该见到 walk_to
        e.anim_sleeping = true;
        for _ in 0..3 {
            let effects = frame(&mut e, 0.1);
            assert!(!effects.iter().any(|ef| effect_name(ef) == "walk_to"));
        }
        // 收场 → walk_to 放行
        e.anim_sleeping = false;
        e.tail_busy = false;
        let mut pass = false;
        for _ in 0..3 {
            if frame(&mut e, 0.1)
                .iter()
                .any(|ef| effect_name(ef) == "walk_to")
            {
                pass = true;
            }
        }
        assert!(pass, "收场后组合内 walk_to 应放行");
        assert!(!seen_walk || e.tail_busy, "收场前 walk_to 不应进时间线");
    }

    #[test]
    fn non_sleep_steps_unaffected() {
        // 无 Sleep 的队列零影响：wait 步骤照旧串行
        let mut e = Engine::new();
        e.enqueue(vec![Step::Wait { dur_ms: 200.0 }]);
        e.enqueue(vec![Step::WalkTo { x: 1.0, y: 1.0 }]);
        let mut names = Vec::new();
        for _ in 0..4 {
            for ef in frame(&mut e, 0.1) {
                names.push(effect_name(&ef));
            }
        }
        assert!(names.contains(&"walk_to"), "无睡眠时 walk 照常: {names:?}");
    }

    #[test]
    fn composite_dispatch_respects_queue_cap() {
        // 组合动作分发与 enqueue 同一 64 上限（千步组合不可绕过排队防线）
        let mut e = Engine::new();
        let resp = e.handle_json(
            r#"{"action":"define","name":"小组合","steps":[{"action":"wait","dur_ms":100}]}"#,
        );
        assert!(resp.contains(r#""ok":true"#), "define 应成功: {resp}");

        for i in 0..64 {
            let resp = e.handle_json(r#"{"action":"小组合"}"#);
            assert!(
                resp.contains(r#""ok":true"#),
                "第 {} 个应入队: {resp}",
                i + 1
            );
        }
        let resp = e.handle_json(r#"{"action":"小组合"}"#);
        assert!(resp.contains("动作队列已满"), "第 65 个应被拒: {resp}");
    }

    #[test]
    fn config_set_unknown_key_reports_error() {
        // 未知配置键必须 ok:false 且进 state.last_error（Agent 静默失败防线）
        let mut e = Engine::new();
        // 模拟 app 接线：只认识 sound 键
        e.hooks.config_set = Box::new(|key, _| {
            if key == "sound" {
                ConfigSetVerdict::Applied
            } else {
                ConfigSetVerdict::UnknownKey
            }
        });
        let resp = e.handle_json(r#"{"action":"config_set","key":"没有这个键","value":1}"#);
        assert!(resp.contains(r#""ok":false"#), "未知键应报错: {resp}");
        assert!(resp.contains("未知配置键"), "错误消息应可读: {resp}");
        let resp = e.handle_json(r#"{"action":"state"}"#);
        let v: Value = serde_json::from_str(&resp).unwrap();
        assert!(
            v["state"]["last_error"]
                .as_str()
                .unwrap_or("")
                .contains("没有这个键"),
            "last_error 应记录: {resp}"
        );
        // 已知键仍成功
        let resp = e.handle_json(r#"{"action":"config_set","key":"sound","value":true}"#);
        assert!(resp.contains(r#""ok":true"#), "已知键应成功: {resp}");
    }

    #[test]
    fn config_set_bad_value_reports_error_not_fake_success() {
        // BUG-20261224-006：值类型不合法必须 ok:false + last_error，
        // 不许静默取缺省值假成功
        let mut e = Engine::new();
        e.hooks.config_set = Box::new(|key, value| {
            if key == "sound" {
                return match value.as_bool() {
                    Some(_) => ConfigSetVerdict::Applied,
                    None => ConfigSetVerdict::BadValue("需要布尔值"),
                };
            }
            ConfigSetVerdict::UnknownKey
        });
        let resp = e.handle_json(r#"{"action":"config_set","key":"sound","value":"开"}"#);
        assert!(resp.contains(r#""ok":false"#), "坏值应报错: {resp}");
        assert!(resp.contains("值不合法"), "错误消息应说明值不合法: {resp}");
        assert!(resp.contains("需要布尔值"), "错误消息应带原因: {resp}");
        let resp = e.handle_json(r#"{"action":"state"}"#);
        let v: Value = serde_json::from_str(&resp).unwrap();
        assert!(
            v["state"]["last_error"]
                .as_str()
                .unwrap_or("")
                .contains("sound"),
            "坏值也应进 last_error: {resp}"
        );
        // 合法值仍成功
        let resp = e.handle_json(r#"{"action":"config_set","key":"sound","value":false}"#);
        assert!(resp.contains(r#""ok":true"#), "合法值应成功: {resp}");
    }

    #[test]
    fn set_joint_validates_name_and_enqueues() {
        // 未知关节名回 ok:false + 可用名单；已知关节入队并在展开时转 id 下发
        let mut e = Engine::new();
        let resp = e.handle_json(r#"{"action":"set_joint","joint":"胳膊","deg":30}"#);
        assert!(resp.contains(r#""ok":false"#), "未知关节应报错: {resp}");
        assert!(resp.contains("arm_pitch_l"), "错误消息应含可用名单: {resp}");
        let resp =
            e.handle_json(r#"{"action":"set_joint","joint":"arm_pitch_l","deg":-86,"dur_ms":900}"#);
        assert!(resp.contains(r#""ok":true"#), "已知关节应入队: {resp}");
        // 展开后应产出 set_joint 效果（deg 转弧度）
        let effects = e.update(0.016);
        let hit = effects.iter().any(|ef| match ef {
            Effect::SetJoint { id, rad, dur_ms } => {
                *id == 5 && (*rad - (-86f32).to_radians()).abs() < 1e-4 && *dur_ms == 900.0
            }
            _ => false,
        });
        assert!(hit, "应有 SetJoint 效果: {effects:?}");
    }

    #[test]
    fn action_events_start_done_on_stack_changes() {
        // 组合动作 start/done 事件推送：栈顶变化即事件边界，stop 打断=done
        let mut e = Engine::new();
        let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let ev2 = events.clone();
        e.hooks.action_event = Box::new(move |phase, name| {
            ev2.lock()
                .unwrap()
                .push((phase.to_string(), name.to_string()));
        });
        e.handle_json(
            r#"{"action":"define","name":"事件测试","steps":[{"action":"wait","dur_ms":50},{"action":"wait","dur_ms":50}]}"#,
        );
        e.handle_json(r#"{"action":"事件测试"}"#);
        e.update(0.016); // 首帧：弹出实例开始执行
        assert!(
            events
                .lock()
                .unwrap()
                .contains(&("start".into(), "事件测试".into())),
            "应有 start 事件: {:?}",
            events.lock().unwrap()
        );
        for _ in 0..20 {
            e.update(0.016); // 睡完 100ms
        }
        assert!(
            events
                .lock()
                .unwrap()
                .contains(&("done".into(), "事件测试".into())),
            "动作完成后应有 done 事件: {:?}",
            events.lock().unwrap()
        );

        // looped 动作：start 后一直不 done，stop 打断才 done
        let events2 = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let ev3 = events2.clone();
        e.hooks.action_event = Box::new(move |phase, name| {
            ev3.lock()
                .unwrap()
                .push((phase.to_string(), name.to_string()));
        });
        e.handle_json(
            r#"{"action":"define","name":"循环动作","steps":[{"action":"wait","dur_ms":30}],"looped":true}"#,
        );
        e.handle_json(r#"{"action":"循环动作"}"#);
        for _ in 0..5 {
            e.update(0.016);
        }
        assert!(
            events2
                .lock()
                .unwrap()
                .contains(&("start".into(), "循环动作".into())),
            "looped 应有 start: {:?}",
            events2.lock().unwrap()
        );
        assert!(
            !events2.lock().unwrap().iter().any(|(p, _)| p == "done"),
            "looped 未停不应 done: {:?}",
            events2.lock().unwrap()
        );
        e.handle_json(r#"{"action":"stop"}"#);
        e.update(0.016);
        assert!(
            events2
                .lock()
                .unwrap()
                .contains(&("done".into(), "循环动作".into())),
            "stop 打断应有 done: {:?}",
            events2.lock().unwrap()
        );
    }
}

#[cfg(test)]
mod auto_mons_tests {
    //! 自主散步跨屏：auto_mons 非空（>1 屏）时等权选屏取点（跨屏闲逛），
    //! 空表退化 auto_area 单矩形（回归安全网）。

    use super::*;

    /// 反复触发自主行为，收集散步落点（每轮后清队，防无限堆积）
    fn collect_walks(e: &mut Engine, rounds: usize) -> Vec<(f32, f32)> {
        let mut pts = Vec::new();
        for _ in 0..rounds {
            e.spawn_auto_behavior();
            for inst in e.queue.drain(..) {
                for step in inst.steps {
                    if let Step::WalkTo { x, y } = step {
                        pts.push((x, y));
                    }
                }
            }
        }
        pts
    }

    fn in_rect(x: f32, y: f32, r: (f32, f32, f32, f32)) -> bool {
        x >= r.0 && x <= r.2 && y >= r.1 && y <= r.3
    }

    #[test]
    fn walk_spread_across_monitors() {
        let mut e = Engine::new();
        // 双屏 eff 矩形（窗 260x380 折算，同 anim 测试）
        e.auto_mons = vec![
            (132.0, 382.0, 1788.0, 1078.0),
            (2052.0, 382.0, 3688.0, 1078.0),
        ];
        let pts = collect_walks(&mut e, 300);
        assert!(!pts.is_empty(), "300 轮（散步占 40%）至少应有落点");
        let (mut a, mut b) = (0, 0);
        for &(x, y) in &pts {
            // m=16 内缩矩形：落点必须严格在屏内且留边
            let in_a = in_rect(x, y, (148.0, 398.0, 1772.0, 1062.0));
            let in_b = in_rect(x, y, (2068.0, 398.0, 3672.0, 1062.0));
            assert!(in_a || in_b, "落点应在某屏 eff 内缩矩形内: ({x},{y})");
            if in_a {
                a += 1
            } else {
                b += 1
            }
        }
        assert!(a > 0 && b > 0, "两屏均应被散步到: a={a} b={b}");
    }

    #[test]
    fn walk_falls_back_to_auto_area() {
        let mut e = Engine::new();
        e.auto_mons = Vec::new();
        e.auto_area = (0.0, 0.0, 800.0, 600.0);
        let pts = collect_walks(&mut e, 300);
        assert!(!pts.is_empty());
        for &(x, y) in &pts {
            assert!(
                in_rect(x, y, (16.0, 16.0, 784.0, 584.0)),
                "空表落点应在 auto_area 内缩矩形内: ({x},{y})"
            );
        }
    }
}

#[cfg(test)]
mod motion_wake_gate_tests {
    //! 位移唤醒门控：位移步骤（walk_to / move_by）撞上 anim 层睡眠或退场
    //! 尾巴，而本实例并非刚睡满的 Sleep 步骤（典型：auto_roam 打盹不经
    //! 引擎时间线，after_sleep 不会置位）。须先唤醒、等退场倒放收完再放行
    //! 位移——不门控的话 anim 守卫拒走，位移命令被静默吞掉（回执 ok、
    //! 宠物不动）。anim 信号由测试直接回填模拟。

    use super::*;

    /// 驱动一帧，返回（效果名列表, MoveStep 位移合计）
    fn frame2(e: &mut Engine, dt: f32) -> (Vec<&'static str>, f32) {
        let mut names = Vec::new();
        let mut moved = 0.0;
        for ef in e.update(dt) {
            match ef {
                Effect::Sleep { .. } => names.push("sleep"),
                Effect::Wake => names.push("wake"),
                Effect::WalkTo { .. } => names.push("walk_to"),
                Effect::MoveStep { dx, .. } => {
                    moved += dx;
                    names.push("move_step");
                }
                Effect::Jump { .. } => names.push("jump"),
                _ => names.push("other"),
            }
        }
        (names, moved)
    }

    /// 驱动一帧，返回效果名列表
    fn frame(e: &mut Engine, dt: f32) -> Vec<&'static str> {
        frame2(e, dt).0
    }

    /// 驱动一帧，收集 MoveStep 的位移量
    fn move_sum(e: &mut Engine, dt: f32) -> f32 {
        frame2(e, dt).1
    }

    #[test]
    fn walk_to_during_anim_nap_wakes_then_waits_tail() {
        let mut e = Engine::new();
        e.anim_sleeping = true; // anim 层打盹中：引擎时间线空闲
        let resp = e.handle_json(r#"{"action":"walk_to","x":300,"y":200}"#);
        assert!(resp.contains(r#""ok":true"#), "{resp}");
        assert_eq!(e.busy_count(), 1);

        // 睡着：恰补发一次 Wake，位移不放行
        let mut wake = 0;
        for _ in 0..5 {
            let n = frame(&mut e, 0.05);
            wake += n.iter().filter(|n| **n == "wake").count();
            assert!(!n.contains(&"walk_to"), "睡着时 walk_to 不该出现: {n:?}");
        }
        assert_eq!(wake, 1, "睡着时应恰发一次 Wake: {wake}");
        assert_eq!(e.busy_count(), 1, "位移实例应仍在等收场");

        // 醒了但退场倒放中：不放行、不重复发 Wake
        e.anim_sleeping = false;
        e.tail_busy = true;
        for _ in 0..5 {
            let n = frame(&mut e, 0.05);
            assert!(!n.contains(&"walk_to"), "倒放中 walk_to 不该出现: {n:?}");
            assert!(!n.contains(&"wake"), "收场中不该重复发 Wake: {n:?}");
        }

        // 收场完毕：位移放行（walk_to 发效果即完成）
        e.tail_busy = false;
        let n = frame(&mut e, 0.05);
        assert_eq!(n, vec!["walk_to"], "收场完毕应恰放行一次 walk_to: {n:?}");
        assert_eq!(e.busy_count(), 0);
    }

    #[test]
    fn walk_to_during_tail_only_waits_without_wake() {
        // 已醒、只剩退场尾巴：不必再发 Wake，安静等尾巴收完再走
        let mut e = Engine::new();
        e.anim_sleeping = false;
        e.tail_busy = true;
        e.enqueue(vec![Step::WalkTo { x: 10.0, y: 10.0 }]);
        for _ in 0..4 {
            let n = frame(&mut e, 0.05);
            assert!(n.is_empty(), "尾态只应安静等待: {n:?}");
        }
        e.tail_busy = false;
        assert_eq!(frame(&mut e, 0.05), vec!["walk_to"]);
    }

    #[test]
    fn move_by_during_anim_nap_waits_then_completes_full_distance() {
        let mut e = Engine::new();
        e.anim_sleeping = true;
        let resp = e.handle_json(r#"{"action":"move_by","dx":100,"dy":0,"dur_ms":1000}"#);
        assert!(resp.contains(r#""ok":true"#), "{resp}");
        // 睡着：只发 Wake，一像素都不位移
        let mut moved = 0.0;
        let mut woke = false;
        for _ in 0..5 {
            let (n, mv) = frame2(&mut e, 0.1);
            moved += mv;
            assert!(!n.contains(&"move_step"), "睡着时不该位移: {n:?}");
            woke |= n.contains(&"wake");
        }
        assert!(woke, "睡着时应补发 Wake");
        assert_eq!(moved, 0.0);
        e.anim_sleeping = false;
        e.tail_busy = true;
        for _ in 0..5 {
            let n = frame(&mut e, 0.1);
            assert!(!n.contains(&"move_step"), "倒放中不该位移: {n:?}");
        }
        // 收场完毕：余下位移全量放行
        e.tail_busy = false;
        for _ in 0..20 {
            moved += move_sum(&mut e, 0.1);
        }
        assert!((moved - 100.0).abs() < 0.5, "move_by 应走完全程: {moved}");
        assert_eq!(e.busy_count(), 0);
    }

    #[test]
    fn move_by_midflight_nap_pauses_and_resumes() {
        // move_by 走到一半撞上打盹：余下位移不能被 anim 守卫吞掉——
        // 挂起（唤醒）→ 等收场 → 从停下的地方续走完全程
        let mut e = Engine::new();
        e.handle_json(r#"{"action":"move_by","dx":100,"dy":0,"dur_ms":1000}"#);
        let mut moved = 0.0;
        for _ in 0..3 {
            moved += move_sum(&mut e, 0.1);
        }
        assert!((moved - 30.0).abs() < 0.5, "前 3 帧应走 30px: {moved}");

        e.anim_sleeping = true; // 走到一半睡着
        for _ in 0..5 {
            let n = frame(&mut e, 0.1);
            assert!(!n.contains(&"move_step"), "睡着时不该位移: {n:?}");
        }
        e.anim_sleeping = false;
        e.tail_busy = true;
        for _ in 0..5 {
            let n = frame(&mut e, 0.1);
            assert!(n.is_empty(), "倒放中应安静等待: {n:?}");
        }
        e.tail_busy = false;
        for _ in 0..20 {
            moved += move_sum(&mut e, 0.1);
        }
        assert!((moved - 100.0).abs() < 0.5, "续走后应走完全程: {moved}");
    }

    #[test]
    fn composite_motion_step_is_gated_too() {
        // 组合动作内的位移步骤同样门控：wait 走完撞上睡眠 → 先唤醒，不进位移
        let mut e = Engine::new();
        let resp = e.handle_json(
            r#"{"action":"define","name":"混合","steps":[{"action":"wait","dur_ms":100},{"action":"walk_to","x":50,"y":60}]}"#,
        );
        assert!(resp.contains(r#""ok":true"#), "{resp}");
        e.anim_sleeping = true;
        e.handle_json(r#"{"action":"混合"}"#);
        let mut woke = false;
        for _ in 0..4 {
            let n = frame(&mut e, 0.1);
            assert!(
                !n.contains(&"walk_to"),
                "睡着时组合内 walk_to 不该出现: {n:?}"
            );
            woke |= n.contains(&"wake");
        }
        assert!(woke, "应补发 Wake");
        e.anim_sleeping = false;
        e.tail_busy = true;
        assert!(!frame(&mut e, 0.1).contains(&"walk_to"));
        e.tail_busy = false;
        assert_eq!(
            frame(&mut e, 0.1),
            vec!["walk_to"],
            "收场完毕组合内 walk_to 应放行"
        );
    }

    #[test]
    fn autonomous_walk_is_gated_like_explicit() {
        // 自主散步撞上 anim 层打盹：同款叫醒→等收场→再走（pet3「叫醒即走」
        // 的无棺材版）；不门控则被 anim 守卫拒掉、自主散步静默丢失
        let mut e = Engine::new();
        e.anim_sleeping = true;
        e.enqueue_named("自主·散步", vec![Step::WalkTo { x: 20.0, y: 30.0 }]);
        let mut wake = 0;
        for _ in 0..4 {
            let n = frame(&mut e, 0.05);
            wake += n.iter().filter(|n| **n == "wake").count();
            assert!(!n.contains(&"walk_to"), "睡着时自主散步不该放行: {n:?}");
        }
        assert_eq!(wake, 1, "应恰补发一次 Wake: {wake}");
        e.anim_sleeping = false;
        e.tail_busy = true;
        for _ in 0..4 {
            assert!(frame(&mut e, 0.05).is_empty());
        }
        e.tail_busy = false;
        assert_eq!(frame(&mut e, 0.05), vec!["walk_to"]);
    }

    #[test]
    fn stale_wake_sent_does_not_starve_the_gate() {
        // 此前打盹中发过顶层 wake（队列空）会留下 wake_sent=true：新一轮
        // 门控必须照常补发 Wake，否则宠物睡着时位移永远等不到叫醒
        let mut e = Engine::new();
        e.wake_sent = true;
        e.anim_sleeping = true;
        e.enqueue(vec![Step::WalkTo { x: 1.0, y: 1.0 }]);
        let mut wake = 0;
        for _ in 0..3 {
            wake += frame(&mut e, 0.05).iter().filter(|n| **n == "wake").count();
        }
        assert_eq!(wake, 1, "陈旧标记不该压掉本轮 Wake: {wake}");
    }

    #[test]
    fn awake_and_no_tail_motion_is_immediate() {
        let mut e = Engine::new();
        e.enqueue(vec![Step::WalkTo { x: 1.0, y: 1.0 }]);
        assert_eq!(frame(&mut e, 0.05), vec!["walk_to"]);
    }

    #[test]
    fn queue_order_is_kept_behind_gated_motion() {
        // 被门控的位移排在前面时，后面的实例不许插队先跑
        let mut e = Engine::new();
        e.anim_sleeping = true;
        e.enqueue(vec![Step::WalkTo { x: 1.0, y: 1.0 }]);
        e.enqueue(vec![Step::Jump {
            height: 3.0,
            dur_ms: 500.0,
        }]);
        for _ in 0..3 {
            let n = frame(&mut e, 0.05);
            assert!(!n.contains(&"jump"), "位移放行前 jump 不该先跑: {n:?}");
        }
        e.anim_sleeping = false;
        e.tail_busy = false;
        assert_eq!(
            frame(&mut e, 0.05),
            vec!["walk_to", "jump"],
            "收场后按序放行"
        );
    }
}

#[cfg(test)]
mod moveby_convergence_tests {
    //! MoveBy 收敛性回归：步长必须按剩余量钳制。帧时间抖动（RDP 掉帧/
    //! 挂起恢复）可让单帧步长越过剩余量——不钳制则剩余量变负且
    //! |left|<1 永不成立，宠物以恒速狂奔永不收敛（原码缺陷：单测全用
    //! 固定 dt 收敛精确，从未暴露；活体首跑即触发）。

    use super::*;

    /// 累计一帧的 MoveStep 位移
    fn step_sum(e: &mut Engine, dt: f32) -> f32 {
        e.update(dt)
            .into_iter()
            .filter_map(|ef| match ef {
                Effect::MoveStep { dx, .. } => Some(dx),
                _ => None,
            })
            .sum()
    }

    #[test]
    fn move_by_overshoot_frame_still_converges() {
        // 速率 275px/s（dx=220, dur_ms=800）；单帧 dt=1.0s 步长 275px
        // 越过剩余 220px——钳制后一步走完收敛，不得过冲发散
        let mut e = Engine::new();
        e.handle_json(r#"{"action":"move_by","dx":220,"dy":0,"dur_ms":800}"#);
        let mut moved = 0.0;
        for _ in 0..20 {
            moved += step_sum(&mut e, 1.0);
            if e.busy_count() == 0 {
                break;
            }
        }
        assert_eq!(e.busy_count(), 0, "过冲帧后必须收敛，不得发散");
        assert!(
            (moved - 220.0).abs() < 0.01,
            "位移合计应恰为 dx=220（不过冲）：{moved}"
        );
    }

    #[test]
    fn move_by_bursty_dt_total_equals_dx() {
        // 抖动 dt 序列（0.55s 大帧 + 0.01s 小帧交替，模拟掉帧/恢复）：
        // 首个大帧即过冲路径，位移合计必须恒等于 dx、队列必须清空
        let mut e = Engine::new();
        e.handle_json(r#"{"action":"move_by","dx":100,"dy":0,"dur_ms":500}"#);
        let mut moved = 0.0;
        for i in 0..80 {
            let dt = if i % 2 == 0 { 0.55 } else { 0.01 };
            moved += step_sum(&mut e, dt);
            if e.busy_count() == 0 {
                break;
            }
        }
        assert_eq!(e.busy_count(), 0, "抖动 dt 下必须收敛");
        assert!(
            (moved - 100.0).abs() < 0.01,
            "位移合计应恒为 dx=100（步长钳制→总位移不超发令量）：{moved}"
        );
    }
}

#[cfg(test)]
mod reset_escape_tests {
    //! reset 逃生舱语义：清掉一切挂起命令再重置。原码 reset 自身入队
    //! 不清场——队头被堵死（发散位移/超长动作）时 reset 排在后面永远
    //! 执行不到，宠物无法自救（runaway 事故实证：q=4 全堵死、walk_to
    //! 与后续 reset 全部排队无效，只能 quit 重建）。

    use super::*;

    #[test]
    fn reset_clears_poisoned_queue_instead_of_queuing_behind_it() {
        let mut e = Engine::new();
        e.handle_json(r#"{"action":"move_by","dx":5000,"dy":0,"dur_ms":60000}"#); // 超长位移堵队头
        e.handle_json(r#"{"action":"walk_to","x":100,"y":100}"#);
        assert_eq!(e.busy_count(), 2);

        let resp = e.handle_json(r#"{"action":"reset"}"#);
        assert!(resp.contains(r#""ok":true"#), "{resp}");
        assert_eq!(e.busy_count(), 1, "reset 应清空队列，只剩自身");

        // 数帧内走完 reset（清场后队列唯一），不再残留
        for _ in 0..10 {
            let _ = e.update(0.05);
            if e.busy_count() == 0 {
                break;
            }
        }
        assert_eq!(e.busy_count(), 0, "reset 后时间线应在数帧内清空");
    }

    #[test]
    fn reset_discards_stuck_sleep_instance_and_lands_reset_effect() {
        // 卡死的 Sleep 实例（睡满 60s 才醒）同样被清场丢弃；
        // Step::Reset 走时间线落地 Effect::Reset（清临时效果，
        // 不推 Idle——reset 保持「不唤醒睡眠宠物」的原语义）
        let mut e = Engine::new();
        e.handle_json(r#"{"action":"sleep","dur_ms":60000}"#);
        assert_eq!(e.busy_count(), 1);

        e.handle_json(r#"{"action":"reset"}"#);
        assert_eq!(e.busy_count(), 1, "队列已清，只剩 reset 自身");

        // 数帧内 Step::Reset 执行完毕（落地 Effect::Reset），时间线清空
        let mut landed = false;
        for _ in 0..10 {
            if e.update(0.05).iter().any(|ef| matches!(ef, Effect::Reset)) {
                landed = true;
            }
            if e.busy_count() == 0 {
                break;
            }
        }
        assert_eq!(e.busy_count(), 0, "reset 后时间线应在数帧内清空");
        assert!(landed, "reset 应落地 Effect::Reset");
    }
}

#[cfg(test)]
mod define_reserved_name_tests {
    //! define 保留名闸（BUG-20261224-008）：自定义动作名不许遮蔽任何顶层
    //! 命令，否则组合动作分发抢先吞掉同名命令——`{"action":"state"}` 变
    //! `{"ok":true,"queued":N}`（state 变哑、quit/stop 被劫持、监督探针误判
    //! 宠物已死触发重拉风暴），且影子随 actions.json 持久化、启动时被
    //! import 回来。

    use super::*;

    /// 当前词表全集：探测 JSON 必须覆盖每个变体的必填字段——未来给 `Cmd`
    /// 加变体时若没同步扩充 `is_command_name` 的探测，这里会红出来
    const ALL_COMMAND_NAMES: [&str; 27] = [
        // 元命令
        "list",
        "state",
        "stop",
        "auto_start",
        "auto_stop",
        "quit",
        "define",
        "undefine",
        "config_get",
        "config_set",
        // 原语
        "say",
        "jump",
        "pose",
        "look",
        "set_color",
        "move_by",
        "wait",
        "sleep",
        "wake",
        "idle",
        "console",
        "walk_to",
        "emote",
        "run",
        "reset",
        "speed",
        "set_joint",
    ];

    #[test]
    fn every_command_name_is_recognized_as_reserved() {
        for name in ALL_COMMAND_NAMES {
            assert!(
                is_command_name(name),
                "{name} 应被识别为保留命令名（探测 JSON 缺该变体的必填字段？）"
            );
        }
        assert!(!is_command_name("跳舞"), "普通名字不保留");
        assert!(!is_command_name("state_like"), "近似名不保留");
    }

    #[test]
    fn define_a_meta_name_is_rejected_and_state_still_works() {
        let mut e = Engine::new();
        let resp: Value = serde_json::from_str(&e.handle_json(
            r#"{"action":"define","name":"state","steps":[{"action":"wait","dur_ms":100}]}"#,
        ))
        .unwrap();
        assert_eq!(resp["ok"], false, "define 保留名应被拒绝: {resp}");
        assert!(
            resp["err"].as_str().unwrap_or("").contains("保留"),
            "错误要说人话: {resp}"
        );

        // 关键回归面：state 仍是查询，不是被劫持后的 queued
        let resp: Value = serde_json::from_str(&e.handle_json(r#"{"action":"state"}"#)).unwrap();
        assert_eq!(resp["ok"], true, "{resp}");
        assert!(
            resp.get("queued").is_none(),
            "state 不许被组合分发吞掉: {resp}"
        );
        assert!(resp["state"].is_object(), "state 应返回状态快照: {resp}");

        // 也没有写进注册表、不会被导出持久化
        let exported = e.export_defines();
        assert!(
            !exported.to_string().contains(r#""name":"state""#),
            "保留名影子不许进持久化: {exported}"
        );
    }

    #[test]
    fn poisoned_import_skips_reserved_names() {
        let mut e = Engine::new();
        e.import_defines(&json!({"defines": [
            {"name": "state", "desc": "毒数据", "steps": [{"action": "wait", "dur_ms": 50}]},
            {"name": "quit", "desc": "毒数据", "steps": [{"action": "wait", "dur_ms": 50}]},
            {"name": "正常的", "desc": "", "steps": [{"action": "wait", "dur_ms": 50}]}
        ]}));
        // 保留名没进来，正常名字进来了
        let s = e.export_defines().to_string();
        assert!(!s.contains(r#""name":"state""#), "{s}");
        assert!(!s.contains(r#""name":"quit""#), "{s}");
        assert!(s.contains("正常的"), "{s}");
    }
}

/// 数值域防线（BUG-20261224-017）：所有数值入参必须可表示为有限 f32——
/// JSON 数 `1e39` 经 serde f64→f32 落成 inf，MoveBy 的
/// `(*rx * dt).clamp(-left.abs(), left.abs())` 在下一帧变成对 NaN 钳制，
/// 触发 f32::clamp 的 min>max 断言 panic（引擎宿主线程）。
#[cfg(test)]
mod numeric_domain_tests {
    use super::*;
    use std::panic::{catch_unwind, AssertUnwindSafe};

    fn pump(e: &mut Engine, frames: usize) {
        for _ in 0..frames {
            for _fx in e.update(0.05) {}
        }
    }

    fn pump_no_panic(e: &mut Engine, frames: usize, what: &str) {
        let got = catch_unwind(AssertUnwindSafe(|| pump(e, frames)));
        assert!(
            got.is_ok(),
            "{what}: update panic: {:?}",
            got.err().map(|p| {
                if let Some(s) = p.downcast_ref::<String>() {
                    s.clone()
                } else if let Some(s) = p.downcast_ref::<&str>() {
                    (*s).to_string()
                } else {
                    "非字符串载荷".into()
                }
            })
        );
    }

    /// 越界数被拒绝 + last_error 让 Agent 可见（state 面）+ 不入队。
    #[test]
    fn out_of_range_move_by_rejected_and_visible_in_state() {
        let mut e = Engine::new();
        let resp = e.handle_json(r#"{"action":"move_by","dx":1e39,"dy":0,"dur_ms":100}"#);
        assert!(!resp.contains(r#""ok":true"#), "越界数必须拒绝: {resp}");
        assert!(resp.contains("dx"), "错误必须指认越界字段: {resp}");
        assert_eq!(e.busy_count(), 0, "被拒命令不得入队");
        let st = e.handle_json(r#"{"action":"state"}"#);
        assert!(st.contains("dx"), "last_error 必须可被 Agent 看见: {st}");
    }

    /// 即使解析面漏了，update 循环也绝不 panic（纵深）；修复后此路径根本
    /// 不会入队，busy 归 0。
    #[test]
    fn hostile_move_by_never_panics_engine_update() {
        let mut e = Engine::new();
        let resp = e.handle_json(r#"{"action":"move_by","dx":1e39,"dy":0,"dur_ms":100}"#);
        let _ = resp;
        pump_no_panic(&mut e, 5, "hostile move_by");
        assert_eq!(e.busy_count(), 0);
    }

    /// 逐字段扫：每个数值字段喂 1e39（f64→f32=inf）都必须被拒绝且不 panic。
    #[test]
    fn every_numeric_field_out_of_f32_range_is_rejected() {
        let cases: Vec<(&str, String)> = vec![
            ("walk_to.x", r#"{"action":"walk_to","x":1e39,"y":0}"#.into()),
            (
                "walk_to.y",
                r#"{"action":"walk_to","x":0,"y":-1e39}"#.into(),
            ),
            ("wait.dur_ms", r#"{"action":"wait","dur_ms":1e39}"#.into()),
            (
                "say.dur_ms",
                r#"{"action":"say","text":"x","dur_ms":1e39}"#.into(),
            ),
            (
                "jump.height",
                r#"{"action":"jump","height":1e39,"dur_ms":600}"#.into(),
            ),
            (
                "pose.dur_ms",
                r#"{"action":"pose","name":"idle","dur_ms":1e39}"#.into(),
            ),
            (
                "look.y",
                r#"{"action":"look","x":0,"y":-1e39,"dur_ms":100}"#.into(),
            ),
            ("sleep.dur_ms", r#"{"action":"sleep","dur_ms":1e39}"#.into()),
            (
                "emote.dur_ms",
                r#"{"action":"emote","kind":"happy","dur_ms":1e39}"#.into(),
            ),
            ("speed.v", r#"{"action":"speed","v":1e39}"#.into()),
            (
                "set_joint.deg",
                r#"{"action":"set_joint","joint":"arm","deg":1e39,"dur_ms":100}"#.into(),
            ),
            (
                "move_by.dur_ms",
                r#"{"action":"move_by","dx":1,"dy":1,"dur_ms":1e39}"#.into(),
            ),
        ];
        for (label, line) in cases {
            let mut e = Engine::new();
            let resp = e.handle_json(&line);
            assert!(!resp.contains(r#""ok":true"#), "{label}: 必须拒绝: {resp}");
            assert_eq!(e.busy_count(), 0, "{label}: 被拒命令不得入队");
            pump_no_panic(&mut e, 3, label);
        }
    }

    /// define 的嵌套 steps 同罩：顶层命令带越界 step 必须整体拒绝。
    #[test]
    fn define_with_out_of_range_step_rejected() {
        let mut e = Engine::new();
        let resp = e.handle_json(
            r#"{"action":"define","name":"坏动作","steps":[{"action":"move_by","dx":1,"dy":1e39,"dur_ms":100}]}"#,
        );
        assert!(!resp.contains(r#""ok":true"#), "嵌套越界必须拒绝: {resp}");
        assert!(resp.contains("steps"), "错误必须指认嵌套路径: {resp}");
        let exported = e.export_defines().to_string();
        assert!(
            !exported.contains("坏动作"),
            "坏 define 不得入册: {exported}"
        );
    }

    /// 启动导入（persist 面同源入口）：含越界 step 的条目跳过，其余照常。
    #[test]
    fn poisoned_import_step_out_of_range_is_skipped() {
        let mut e = Engine::new();
        e.import_defines(&json!({"defines": [
            {"name": "越界动作", "steps": [
                {"action": "move_by", "dx": 1, "dy": 1e39, "dur_ms": 100}
            ]},
            {"name": "正常动作", "steps": [{"action": "wait", "dur_ms": 50}]}
        ]}));
        let exported = e.export_defines().to_string();
        assert!(!exported.contains("越界动作"), "{exported}");
        assert!(exported.contains("正常动作"), "{exported}");
    }

    /// 边界内放行（诚实边界）：f32 可表示的有限大值照常工作——
    /// 3.4028235e38（≈f32::MAX）放行；1e37 位移正常收敛；
    /// 3.5e38（f64→f32=inf）拒绝。
    #[test]
    fn finite_values_within_f32_are_accepted() {
        let mut e = Engine::new();
        let resp = e.handle_json(r#"{"action":"walk_to","x":3.4028235e38,"y":-3.4028235e38}"#);
        assert!(resp.contains(r#""ok":true"#), "f32 边界内必须放行: {resp}");

        let resp2 = e.handle_json(r#"{"action":"move_by","dx":1e37,"dy":-1e37,"dur_ms":100}"#);
        assert!(resp2.contains(r#""ok":true"#), "{resp2}");
        let mut total = 0.0f64;
        for _ in 0..10 {
            for fx in e.update(0.05) {
                if let Effect::MoveStep { dx, .. } = fx {
                    total += dx as f64;
                }
            }
            if e.busy_count() == 0 {
                break;
            }
        }
        assert_eq!(e.busy_count(), 0, "有限大位移必须收敛");
        assert!((total - 1e37).abs() < 1e30, "位移总量应≈1e37，got {total}");

        let resp3 = e.handle_json(r#"{"action":"move_by","dx":3.5e38,"dy":0,"dur_ms":100}"#);
        assert!(
            !resp3.contains(r#""ok":true"#),
            "3.5e38 超出 f32 必须拒绝: {resp3}"
        );
    }
}
