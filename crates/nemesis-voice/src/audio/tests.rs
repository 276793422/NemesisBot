use super::*;

#[test]
fn rate_domain_helper_bounds() {
    // BUG-20261202-030：域内（含边界）通过，0/低于下界/超上界诚实拒绝。
    assert!(ensure_rate_in_audio_domain("t", 16_000).is_ok());
    assert!(ensure_rate_in_audio_domain("t", 1_000).is_ok());
    assert!(ensure_rate_in_audio_domain("t", 768_000).is_ok());
    assert!(ensure_rate_in_audio_domain("t", 0).is_err());
    assert!(ensure_rate_in_audio_domain("t", 999).is_err());
    assert!(ensure_rate_in_audio_domain("t", 768_001).is_err());
}

#[test]
fn resampler_new_rejects_out_of_domain_rates() {
    // BUG-20261202-030 主臂：0 样率 → 比值 Inf → 输出长度 0（静默空音频）
    // / `len × Inf as usize` = usize::MAX（容量炸裂 abort）；超域大样率 →
    // 巨比值饱和膨胀。构造期诚实拒绝，域内边界值放行。
    assert!(Resampler::new(0, 16_000).is_err());
    assert!(Resampler::new(16_000, 0).is_err());
    assert!(Resampler::new(999, 16_000).is_err());
    assert!(Resampler::new(16_000, 768_001).is_err());
    assert!(Resampler::new(1_000, 768_000).is_ok());
}

#[test]
fn resampler_ratio_same_rate_is_one() {
    let r = Resampler::new(16000, 16000).unwrap();
    assert_eq!(r.ratio(), 1.0);
}

#[test]
fn resampler_ratio_downsample_is_less_than_one() {
    // 44100 → 16000
    let r = Resampler::new(44100, 16000).unwrap();
    let ratio = r.ratio();
    assert!((ratio - 16000.0 / 44100.0).abs() < 1e-6);
}

#[test]
fn resampler_ratio_upsample_is_greater_than_one() {
    let r = Resampler::new(8000, 16000).unwrap();
    assert!(r.ratio() > 1.0);
}

#[test]
fn resampler_same_rate_returns_input_unchanged() {
    let mut r = Resampler::new(16000, 16000).unwrap();
    let input = vec![0.1, 0.2, 0.3, 0.4];
    let out = r.resample(&input);
    assert_eq!(out, input);
}

#[test]
fn resampler_empty_input_returns_empty() {
    let mut r = Resampler::new(8000, 16000).unwrap();
    let out = r.resample(&[]);
    assert!(out.is_empty());
}

#[test]
fn resampler_downsample_output_length_shrinks_proportionally() {
    let mut r = Resampler::new(16000, 8000).unwrap();
    let input: Vec<f32> = (0..160).map(|i| i as f32 / 160.0).collect();
    let out = r.resample(&input);
    // 160 samples / (16000/8000) = 80 samples expected
    assert!(
        (out.len() as i32 - 80).abs() <= 1,
        "expected ~80 samples, got {}",
        out.len()
    );
}

#[test]
fn resampler_upsample_output_length_grows_proportionally() {
    let mut r = Resampler::new(8000, 16000).unwrap();
    let input: Vec<f32> = (0..40).map(|i| i as f32 / 40.0).collect();
    let out = r.resample(&input);
    // 40 * (16000/8000) = 80 samples expected
    assert!(
        (out.len() as i32 - 80).abs() <= 1,
        "expected ~80 samples, got {}",
        out.len()
    );
}

#[test]
fn resampler_preserves_constant_signal_amplitude() {
    // Linear interpolation of a constant signal should yield the same constant
    let mut r = Resampler::new(8000, 16000).unwrap();
    let input = vec![0.5_f32; 100];
    let out = r.resample(&input);
    // All interior samples should be 0.5 (boundary effects may differ)
    let interior_max = out.iter().take(150).cloned().fold(0.0_f32, f32::max);
    let interior_min = out.iter().take(150).cloned().fold(1.0_f32, f32::min);
    assert!(
        (interior_max - 0.5).abs() < 1e-5 && (interior_min - 0.5).abs() < 1e-5,
        "interior samples should be 0.5, got [{}, {}]",
        interior_min,
        interior_max
    );
}

#[test]
fn resampler_reset_is_noop_safe() {
    let mut r = Resampler::new(8000, 16000).unwrap();
    r.reset(); // Should not panic, should not change state
    assert!(r.ratio() > 1.0);
}

#[test]
fn resampler_new_succeeds_with_unusual_rates() {
    // Edge: low-but-in-domain rates。BUG-20261202-030 域契约：原用例的
    // rate=1/2 属域外（放行会经 `len × rate_out/rate_in` 饱和膨胀臂），
    // 更新为域内低样率同形态断言。
    let r = Resampler::new(1000, 2000).unwrap();
    assert_eq!(r.ratio(), 2.0);

    // Edge: very high rates
    let r2 = Resampler::new(192000, 48000).unwrap();
    assert!(r2.ratio() < 1.0);
}

// ===========================================================================
// 覆盖率冲刺：设备枚举 / 伪设备名 fail-fast / far-end 单例
// 只做 cpal 设备**枚举**与名字匹配失败路径——不 open 任何真实音频流
// （真麦克风/真扬声器打开是红线，报告里列结构性豁免）。
// 【 修订 】：默认设备路径补真机守卫测试（Ok/Err 双收，不断言
// 硬件在场；播放用 gain=0.0 静音，采集只开即弃）——964 行缺口的主体在
// AudioCapture/AudioPlayback 的默认设备路径，纯豁免撑不起口径，改为
// 「有硬件机器覆盖全臂、无硬件机器覆盖 bail 臂」的机器态守卫式。
// ===========================================================================

#[test]
fn list_devices_enumerates_or_fails_cleanly() {
    if ci_audio_unsafe() {
        eprintln!("{CI_AUDIO_SKIP_MSG}");
        return;
    }
    // 有音频栈的机器：返回设备列表（输入在前、输出在后，索引连续）；
    // 无音频栈的 CI：允许 Err（host 构造失败），但绝不能 panic。
    match list_devices() {
        Ok(devices) => {
            for (i, d) in devices.iter().enumerate() {
                assert_eq!(d.index, i, "indices must be contiguous (name={})", d.name);
                assert!(!d.name.is_empty() || d.name == "Unknown");
            }
        }
        Err(e) => {
            let msg = format!("{e}");
            assert!(!msg.is_empty());
        }
    }
}

#[test]
fn audio_capture_bogus_device_name_bails_without_opening_stream() {
    if ci_audio_unsafe() {
        eprintln!("{CI_AUDIO_SKIP_MSG}");
        return;
    }
    let err = format!(
        "{:#}",
        AudioCapture::new("no-such-input-device-xyz")
            .err()
            .expect("must fail")
    );
    assert!(
        err.contains("Input device 'no-such-input-device-xyz' not found"),
        "{err}"
    );
}

#[test]
fn audio_playback_bogus_device_name_bails_without_opening_stream() {
    if ci_audio_unsafe() {
        eprintln!("{CI_AUDIO_SKIP_MSG}");
        return;
    }
    let err = format!(
        "{:#}",
        AudioPlayback::new("no-such-output-device-xyz", 16000, 1.0)
            .err()
            .expect("must fail")
    );
    assert!(
        err.contains("Output device 'no-such-output-device-xyz' not found"),
        "{err}"
    );
}

#[test]
fn far_end_buffer_returns_shared_handle() {
    let a = far_end_buffer();
    let b = far_end_buffer();
    assert!(Arc::ptr_eq(&a, &b), "must be the same shared buffer");
    // 写进一个句柄，另一个句柄可见（AEC 读端语义）
    a.lock().unwrap().push_back(0.5f32);
    assert_eq!(b.lock().unwrap().back(), Some(&0.5));
    // 清理，避免污染其他测试读到的 far-end
    b.lock().unwrap().clear();
}

/// 触碰 FAR_END_RATE 全局态的测试串行锁（同二进制并行默认，不锁会互踩：
/// setter 测试改率期间默认值断言可能并发读到非 48000）。
static FAR_RATE_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn far_end_sample_rate_defaults_to_48000() {
    let _guard = FAR_RATE_LOCK.lock().unwrap();
    // 从未启动过 loopback 时的兜底默认；不写 FAR_END_RATE 保持默认语义
    assert_eq!(far_end_sample_rate(), 48000);
}

#[test]
fn set_far_end_sample_rate_roundtrip_and_default_restore() {
    let _guard = FAR_RATE_LOCK.lock().unwrap();
    // 回归锁：FAR_END_RATE 此前全仓无 store 点（死接线，
    // 注释声称「由 AudioPlayback::new 写入」从未发生）——setter 是 loopback
    // 初始化成功后登记实际参考信号采样率的唯一通路，far_resampler 靠它
    // 把重采样源率钉对。
    set_far_end_sample_rate(44100);
    assert_eq!(far_end_sample_rate(), 44100);
    set_far_end_sample_rate(16000);
    assert_eq!(far_end_sample_rate(), 16000);
    // 还原默认，避免污染其他测试
    set_far_end_sample_rate(48000);
    assert_eq!(far_end_sample_rate(), 48000);
}

#[test]
fn resampler_ratio_and_reset() {
    let mut r = Resampler::new(48000, 16000).unwrap();
    assert!((r.ratio() - 1.0 / 3.0).abs() < 1e-6);
    let out = r.resample(&[1.0, 0.5, 1.0, 0.5, 1.0, 0.5]);
    assert!(!out.is_empty());
    r.reset(); // no-op，但钉住 API 不 panic
    // 同率直通
    let mut same = Resampler::new(16000, 16000).unwrap();
    assert_eq!(same.ratio(), 1.0);
    assert_eq!(same.resample(&[0.25, -0.25]), vec![0.25, -0.25]);
}

// ===========================================================================
// 默认设备路径——机器态守卫式（Ok/Err 双收）
// 有音频硬件的机器覆盖完整臂；无硬件的机器覆盖 default_device bail 臂。
// 播放全部 gain=0.0（静音）；采集开即弃（不消费数据）。
//
// 【 CI 0xc0000005 事故】GitHub windows-2025 runner **有虚拟输出
// endpoint、无输入设备**（capture 测试 400ms sleep 臂在 <10ms 内完成 =
// bail；play_blocking 在飞未归 = 真开了流）。cpal 0.15 WASAPI 后端在其
// 虚拟输出设备上打开/播放输出流时音频线程原生层 ACCESS_VIOLATION，整个
// 测试进程秒死。native AV 无法被 Rust panic 机制捕获，测试探针也无法
// 预判（探针本身就要开流）——因此凡会打开**真实输出流**的测试一律走
// [`hw_audio_enabled`] opt-in 闸（SKIP 约定：eprintln + return）。
// 【 二轮修订】env 门控真流后 CI 二连崩：在飞集合移到
// audio_capture_* / list_devices——**设备枚举/默认设备查询同样挂死+AV**，
// 且行为随并发时序漂移（首轮枚举测试全过、二轮全卡）。崩溃面 = cpal WASAPI
// 在 CI 虚拟音频栈上的任意 host 交互，测试层不可根治 → ci.yml 已
// `--exclude nemesis-voice` 整体规避；本文件凡触碰 cpal host 的测试
// （枚举 4 个 + 真流 3 个）另挂 [`ci_audio_unsafe`] CI 双保险闸。
// ===========================================================================

/// 真实音频硬件测试 opt-in 闸：`NEMESISBOT_VOICE_HW_TESTS=1` 时启用。
fn hw_audio_enabled() -> bool {
    std::env::var("NEMESISBOT_VOICE_HW_TESTS").is_ok_and(|v| v == "1")
}

const HW_AUDIO_SKIP_MSG: &str = "SKIP: 会打开真实输出流（cpal WASAPI 在 CI 虚拟音频设备上播放会 0xc0000005 崩进程，2026-09-01）— 补齐命令：设 NEMESISBOT_VOICE_HW_TESTS=1";

/// CI 虚拟音频栈双保险闸（/09-02 二连崩）：二轮实证崩溃面不止
/// 播放流——GitHub runner 上**设备枚举/默认设备查询**（input_devices /
/// default_input_device）同样挂死 + native AV，且行为随并发时序漂移。
/// ci.yml 已 `--exclude nemesis-voice` 整体规避；此闸是摘掉 exclude 后的
/// 第二道防线：CI=true 且未 opt-in 时，凡触碰 cpal host 的测试一律 SKIP。
fn ci_audio_unsafe() -> bool {
    !hw_audio_enabled() && std::env::var("CI").is_ok_and(|v| v == "true")
}

const CI_AUDIO_SKIP_MSG: &str = "SKIP: 触碰 cpal 设备枚举/打开（GitHub runner 虚拟音频栈上 2026-09-01/09-02 二连崩实证连枚举都挂死+AV）— 补齐命令：设 NEMESISBOT_VOICE_HW_TESTS=1";

#[test]
fn audio_capture_default_device_opens_or_bails_cleanly() {
    if ci_audio_unsafe() {
        eprintln!("{CI_AUDIO_SKIP_MSG}");
        return;
    }
    match AudioCapture::new("") {
        Ok(cap) => {
            assert!(cap.sample_rate > 0, "sample_rate must be positive");
            assert!(
                cap.channels == 1 || cap.channels == 2,
                "channels must be 1 or 2, got {}",
                cap.channels
            );
            // 留 400ms 真采集窗：cpal 的输入回调在音频线程上执行（mono 折混
            // /try_send 封送代码在那跑），立即 drop 会一个回调都收不到
            std::thread::sleep(std::time::Duration::from_millis(400));
            let _ = cap.try_receive();
            drop(cap); // 立即关流，不长期占麦克风
        }
        Err(e) => {
            // 无默认输入设备的机器：default_input_device() None → context bail
            let msg = format!("{e}");
            assert!(msg.contains("No default input device found"), "{msg}");
        }
    }
}

#[test]
fn audio_playback_default_device_opens_or_bails_cleanly() {
    if !hw_audio_enabled() {
        eprintln!("{HW_AUDIO_SKIP_MSG}");
        return;
    }
    match AudioPlayback::new("", 16000, 0.0) {
        Ok(pb) => {
            assert!(pb.sample_rate > 0, "device sample_rate must be positive");
            pb.stop();
            drop(pb);
        }
        Err(e) => {
            let msg = format!("{e}");
            assert!(msg.contains("No default output device found"), "{msg}");
        }
    }
}

#[test]
fn audio_playback_play_blocking_resamples_and_drains() {
    if !hw_audio_enabled() {
        eprintln!("{HW_AUDIO_SKIP_MSG}");
        return;
    }
    // 22050 输入率：Windows shared-mode 设备率是 44100/48000，几乎必然走
    // 重采样臂；增益 0.0 → 放的是静音，不打扰人。短缓冲（~72ms）控制时长。
    let pb = match AudioPlayback::new("", 22050, 0.0) {
        Ok(pb) => pb,
        Err(_) => return, // 无输出设备的机器：bail 臂由上一测试覆盖
    };
    let samples: Vec<f32> = vec![0.0_f32; 1600];
    pb.play_blocking(&samples, 22050).unwrap();

    // 等率直通臂（input == device rate → else 分支不重采样）
    pb.play_blocking(&[0.0_f32; 16], pb.sample_rate).unwrap();

    // stop 清空队列（幂等安全）
    pb.stop();
    pb.stop();
}

#[test]
fn audio_playback_stop_clears_pending_queue() {
    if !hw_audio_enabled() {
        eprintln!("{HW_AUDIO_SKIP_MSG}");
        return;
    }
    let pb = match AudioPlayback::new("", 16000, 0.0) {
        Ok(pb) => pb,
        Err(_) => return,
    };
    // 不 play，直接 stop → 空队列上 clear 无害；再立即关流
    pb.stop();
}
