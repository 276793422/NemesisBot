//! 合成鼓点：跳舞音频。零外部依赖——16-bit PCM 现场合成，
//! winmm PlaySoundW(SND_MEMORY|SND_ASYNC|SND_LOOP) 播内存 WAV。
//!
//! 三种风格：
//! - disco：120 BPM four-on-floor（底鼓每拍 + 反拍 hat + 2/4 拍军鼓），
//!   拍长 0.5s 恰好对齐 DanceStyle::Disco::beat_len，两小节循环无缝
//! - robot：100 BPM 机械拍（硬底鼓 + 金属 blip），拍长 0.6s 对齐 Robot
//! - jiangshi：133 BPM 锣鼓点（低鼓每拍 + 木鱼反拍 + 每小节一记锣），
//!   拍长 0.45s 对齐 Jiangshi——僵尸绕篝火蹦跳的伴奏
//!
//! 缓冲区用 OnceLock 静态缓存（合成一次复用）——SND_MEMORY 要求缓冲区
//! 在播放期间一直存活，静态生命周期是唯一省心的做法。

use std::sync::OnceLock;

use crate::model::DanceStyle;

const SR: u32 = 22050; // 采样率（winmm 对标准率最宽容）

/// 合成一段风格的鼓点循环 WAV（16-bit PCM 单声道）
pub fn synth(style: DanceStyle) -> Vec<u8> {
    let beat = style.beat_len();
    let n_beats = match style {
        DanceStyle::Disco => 8,    // 两小节（4/4），循环有变化不单调
        DanceStyle::Robot => 4,    // 一小节，机械重复即美学
        DanceStyle::Jiangshi => 4, // 一小节：锣每小节一响，木鱼反拍
    };
    let total = (beat * n_beats as f32 * SR as f32) as usize;
    let mut pcm = vec![0i16; total];
    let snare_at = |i: usize| style == DanceStyle::Disco && (i % 4 == 1 || i % 4 == 3);

    for b in 0..n_beats {
        let off = (b as f32 * beat * SR as f32) as usize;
        let half = (beat * SR as f32 * 0.5) as usize;
        let (drum, metallic) = match style {
            DanceStyle::Disco => (true, false),
            DanceStyle::Robot => (true, true),
            DanceStyle::Jiangshi => (true, false),
        };
        if drum {
            add(&mut pcm[off..], &kick());
        }
        if metallic {
            // robot：反拍金属 blip（半拍处），与 snap 定格节奏咬合
            if off + half < pcm.len() {
                add(&mut pcm[off + half..], &blip());
            }
        } else {
            // disco：反拍 hat
            if off + half < pcm.len() {
                add(&mut pcm[off + half..], &hat());
            }
            if snare_at(b) {
                add(&mut pcm[off..], &snare());
            }
        }
        if style == DanceStyle::Jiangshi {
            // 僵尸锣鼓点：每小节首拍一记锣（1.8s 长衰减恰好铺满整小节），
            // 反拍木鱼"笃"（蹦跳落点前起跳的提示音）
            if b % 4 == 0 {
                add(&mut pcm[off..], &gong());
            }
            if off + half < pcm.len() {
                add(&mut pcm[off + half..], &woodblock());
            }
        }
    }
    wav(&pcm)
}

fn add(buf: &mut [i16], sample: &[i16]) {
    for (i, s) in sample.iter().enumerate() {
        if i < buf.len() {
            buf[i] = buf[i].saturating_add(*s);
        }
    }
}

/// 底鼓：140→45Hz 指数下扫 + 快衰减（four-on-floor 的"咚"）
fn kick() -> Vec<i16> {
    let n = (SR as f32 * 0.18) as usize;
    let mut v = Vec::with_capacity(n);
    let mut ph = 0.0f32;
    for i in 0..n {
        let t = i as f32 / SR as f32;
        let f = 45.0 + 95.0 * (-t * 30.0).exp();
        ph += std::f32::consts::TAU * f / SR as f32;
        let env = (-t * 18.0).exp();
        v.push((ph.sin() * env * 0.72 * 32767.0) as i16);
    }
    v
}

/// 军鼓：噪声 + 190Hz 体腔（2/4 拍的"啪"）
fn snare() -> Vec<i16> {
    let n = (SR as f32 * 0.12) as usize;
    let mut v = Vec::with_capacity(n);
    let mut seed = 0x2545_f491u32;
    for i in 0..n {
        let t = i as f32 / SR as f32;
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let noise = (seed >> 16) as f32 / 65536.0 * 2.0 - 1.0;
        let env = (-t * 26.0).exp();
        let body = (std::f32::consts::TAU * 190.0 * t).sin() * 0.4;
        v.push(((noise * 0.6 + body) * env * 0.5 * 32767.0) as i16);
    }
    v
}

/// hat：短噪声高衰减（反拍的"嚓"）
fn hat() -> Vec<i16> {
    let n = (SR as f32 * 0.05) as usize;
    let mut v = Vec::with_capacity(n);
    let mut seed = 0x9e37_79b9u32;
    for i in 0..n {
        let t = i as f32 / SR as f32;
        seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
        let noise = (seed >> 16) as f32 / 65536.0 * 2.0 - 1.0;
        v.push((noise * (-t * 90.0).exp() * 0.3 * 32767.0) as i16);
    }
    v
}

/// 金属 blip：1800Hz 方波短音（robot 的机械"叮"）
fn blip() -> Vec<i16> {
    let n = (SR as f32 * 0.07) as usize;
    let mut v = Vec::with_capacity(n);
    for i in 0..n {
        let t = i as f32 / SR as f32;
        let sq = if (t * 1800.0) % 1.0 < 0.5 { 1.0 } else { -1.0 };
        v.push((sq * (-t * 40.0).exp() * 0.22 * 32767.0) as i16);
    }
    v
}

/// 锣：92Hz 低频正弦长衰减 + 非整数倍金属泛音（僵尸开场"哐——"）。
/// 1.8s 衰减到 ~2%，与小节长度一致，循环回绕近似无缝。
fn gong() -> Vec<i16> {
    let n = (SR as f32 * 1.8) as usize;
    let mut v = Vec::with_capacity(n);
    for i in 0..n {
        let t = i as f32 / SR as f32;
        let env = (-t * 2.4).exp();
        let base = (std::f32::consts::TAU * 92.0 * t).sin();
        let shimmer = (std::f32::consts::TAU * 254.0 * t).sin() * 0.35
            + (std::f32::consts::TAU * 411.0 * t).sin() * 0.18; // 非谐波泛音=锣的"金属感"
        v.push(((base + shimmer) * env * 0.30 * 32767.0) as i16);
    }
    v
}

/// 木鱼：780Hz 短促阻尼正弦 + 起振咔哒（僵尸蹦跳的"笃"）
fn woodblock() -> Vec<i16> {
    let n = (SR as f32 * 0.09) as usize;
    let mut v = Vec::with_capacity(n);
    let mut seed = 0x1234_5678u32;
    for i in 0..n {
        let t = i as f32 / SR as f32;
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let click = (seed >> 16) as f32 / 65536.0 * 2.0 - 1.0;
        let tone = (std::f32::consts::TAU * 780.0 * t).sin();
        let env = (-t * 55.0).exp();
        v.push(((tone * 0.8 + click * 0.25 * (-t * 300.0).exp()) * env * 0.38 * 32767.0) as i16);
    }
    v
}

/// 44 字节标准 WAV 头 + PCM 数据
fn wav(pcm: &[i16]) -> Vec<u8> {
    let data_len = pcm.len() * 2;
    let mut out = Vec::with_capacity(44 + data_len);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len as u32).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // fmt 块长
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // 单声道
    out.extend_from_slice(&SR.to_le_bytes());
    out.extend_from_slice(&(SR * 2).to_le_bytes()); // 字节率
    out.extend_from_slice(&2u16.to_le_bytes()); // 块对齐
    out.extend_from_slice(&16u16.to_le_bytes()); // 位深
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_len as u32).to_le_bytes());
    for s in pcm {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

static BUF: [OnceLock<Vec<u8>>; 3] = [OnceLock::new(), OnceLock::new(), OnceLock::new()];

fn buf_of(style: DanceStyle) -> &'static Vec<u8> {
    let i = match style {
        DanceStyle::Disco => 0,
        DanceStyle::Robot => 1,
        DanceStyle::Jiangshi => 2,
    };
    BUF[i].get_or_init(|| synth(style))
}

/// 开始循环播放某风格的鼓点（异步；已在播会自动切换到新缓冲）
pub fn start(style: DanceStyle) {
    let b = buf_of(style);
    let (data, len) = (b.as_ptr(), b.len() as u32);
    unsafe {
        // SND_MEMORY：data 指向内存 WAV；SND_ASYNC：立即返回；SND_LOOP：循环
        winapi::um::playsoundapi::PlaySoundW(
            data as _,
            std::ptr::null_mut(),
            winapi::um::playsoundapi::SND_MEMORY
                | winapi::um::playsoundapi::SND_ASYNC
                | winapi::um::playsoundapi::SND_LOOP,
        );
    }
    let _ = len; // 缓冲静态存活，len 仅文档语义
}

/// 停止播放
pub fn stop() {
    unsafe {
        winapi::um::playsoundapi::PlaySoundW(std::ptr::null(), std::ptr::null_mut(), 0);
    }
}

// ---- 交互音效（D5）：jump 起跳 / land 落地 / pickup 拿起 ----
// 与跳舞共用 PlaySoundW 单通道：单次播放（不 LOOP）；跳舞鼓点播放中
// 调用方须跳过（app.play_sfx 门控），否则会打断伴奏。

/// 交互音效（一次性，SND_ASYNC 立即返回）。kind: "jump" / "land" / "pickup"
pub fn sfx(kind: &str) {
    static JUMP: OnceLock<Vec<u8>> = OnceLock::new();
    static LAND: OnceLock<Vec<u8>> = OnceLock::new();
    static PICKUP: OnceLock<Vec<u8>> = OnceLock::new();
    let buf = match kind {
        "jump" => JUMP.get_or_init(sfx_jump),
        "land" => LAND.get_or_init(sfx_land),
        "pickup" => PICKUP.get_or_init(sfx_pickup),
        _ => return,
    };
    unsafe {
        winapi::um::playsoundapi::PlaySoundW(
            buf.as_ptr() as _,
            std::ptr::null_mut(),
            winapi::um::playsoundapi::SND_MEMORY | winapi::um::playsoundapi::SND_ASYNC,
        );
    }
}

/// 起跳：260→720Hz 上滑正弦（"啾——"，轻快有弹性）
fn sfx_jump() -> Vec<u8> {
    let n = (SR as f32 * 0.14) as usize;
    let mut pcm = vec![0i16; n];
    for (i, s) in pcm.iter_mut().enumerate() {
        let t = i as f32 / SR as f32;
        let f = 260.0 + 460.0 * (t / 0.14);
        let ph = std::f32::consts::TAU * f * t;
        *s = (ph.sin() * (-t * 14.0).exp() * 0.4 * 32767.0) as i16;
    }
    wav(&pcm)
}

/// 落地/放下：100Hz 闷响短衰减（"咚"，比跳舞底鼓更钝更低）
fn sfx_land() -> Vec<u8> {
    let n = (SR as f32 * 0.1) as usize;
    let mut pcm = vec![0i16; n];
    let mut ph = 0.0f32;
    for (i, s) in pcm.iter_mut().enumerate() {
        let t = i as f32 / SR as f32;
        let f = 100.0 + 40.0 * (-t * 40.0).exp(); // 瞬时下坠感
        ph += std::f32::consts::TAU * f / SR as f32;
        *s = (ph.sin() * (-t * 26.0).exp() * 0.5 * 32767.0) as i16;
    }
    wav(&pcm)
}

/// 拿起：520→880Hz 两音级进短 blip（"叮-叮"，玩具感）
fn sfx_pickup() -> Vec<u8> {
    let n = (SR as f32 * 0.12) as usize;
    let mut pcm = vec![0i16; n];
    for (i, s) in pcm.iter_mut().enumerate() {
        let t = i as f32 / SR as f32;
        // 0..0.06s 520Hz、0.06..0.12s 880Hz，各带独立衰减
        let (f, local) = if t < 0.06 {
            (520.0, t)
        } else {
            (880.0, t - 0.06)
        };
        let env = (-local * 30.0).exp();
        *s = ((std::f32::consts::TAU * f * t).sin() * env * 0.32 * 32767.0) as i16;
    }
    wav(&pcm)
}
