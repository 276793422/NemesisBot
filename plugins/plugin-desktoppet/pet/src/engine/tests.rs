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
        e.hooks.config_set = Box::new(|key, _| key == "sound");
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
