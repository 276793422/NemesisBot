//! 对话窗测试：落位纯函数 + 首建尺寸 + 出帧失败退避。

use super::{
    fail_retry_delay, initial_height, initial_size, place_window, HEIGHT, MON_MARGIN, SIDE_GAP,
    STALL_BACKOFF_MS, WIDTH,
};
use std::time::Duration;

const SIZE: (u32, u32) = (380, 520);
const MON: (i32, i32, u32, u32) = (0, 0, 1920, 1080);

#[test]
fn place_prefers_right_side_bottom_aligned() {
    // 桌宠在屏中偏左：右侧放得下 → 贴桌宠右边，底边对齐桌宠脚底
    let pet = (800, 600, 260, 380);
    let (x, y) = place_window(pet, MON, SIZE);
    assert_eq!(x, 800 + 260 + SIDE_GAP as i32);
    assert_eq!(y, 600 + 380 - 520);
    // 不与桌宠矩形相交
    assert!(x >= pet.0 + pet.2 as i32);
    assert_eq!(y + 520, pet.1 + pet.3 as i32);
}

#[test]
fn place_falls_back_to_left_side() {
    // 桌宠贴右缘：右侧放不下 → 贴桌宠左边
    let pet = (1500, 600, 260, 380);
    let (x, y) = place_window(pet, MON, SIZE);
    assert_eq!(x, 1500 - SIDE_GAP as i32 - 380);
    assert_eq!(y, 460);
    assert!(x + 380 <= pet.0);
}

#[test]
fn place_sticks_to_monitor_left_edge_when_neither_side_fits() {
    // 桌宠本体占满屏宽：两侧都放不下 → 贴显示器左缘
    let pet = (100, 600, 1720, 380);
    let (x, y) = place_window(pet, MON, SIZE);
    assert_eq!(x, 0);
    assert_eq!(y, 460);
}

#[test]
fn place_clamps_into_monitor_vertically() {
    // 桌宠脚底低于显示器底（不应发生，防御）：底边夹回屏底
    let (x, y) = place_window((800, 900, 260, 380), MON, SIZE);
    assert_eq!(x, 1072);
    assert_eq!(y, 1080 - 520);
    // 桌宠在屏顶：窗顶不低于显示器顶
    let (_, y) = place_window((800, 0, 260, 100), MON, SIZE);
    assert_eq!(y, 0);
}

#[test]
fn place_top_aligns_when_window_taller_than_monitor() {
    // 窗比屏高：顶对齐（底边出屏，不再上推成负坐标）
    let (_, y) = place_window((800, 600, 260, 380), MON, (380, 2000));
    assert_eq!(y, 0);
}

#[test]
fn place_handles_negative_coordinate_monitor() {
    // 副屏在主屏左侧（负坐标）：右侧优先 / 左侧回退都不被有符号溢出或
    // 截断破坏
    let mon = (-1920, 0, 1920, 1080);
    let (x, y) = place_window((-1200, 700, 260, 380), mon, SIZE);
    assert_eq!(x, -1200 + 260 + SIDE_GAP as i32);
    assert_eq!(y, 560);
    let (x, _) = place_window((-400, 700, 260, 380), mon, SIZE);
    assert_eq!(x, -400 - SIDE_GAP as i32 - 380);
}

#[test]
fn place_never_overlaps_pet_when_a_side_fits() {
    // 扫一遍桌宠横坐标：屏宽足以容纳「桌宠 + 窗」时，落位矩形与桌宠矩形
    // 不相交且纵向在屏内
    for px in [-1500i32, -900, -300, 0, 200, 600, 1000, 1300, 1650] {
        let pet = (px, 700, 260, 380);
        let (x, y) = place_window(pet, MON, SIZE);
        let overlaps = x < pet.0 + pet.2 as i32
            && x + 380 > pet.0
            && y < pet.1 + pet.3 as i32
            && y + 520 > pet.1;
        assert!(!overlaps, "px={px} 落位 ({x},{y}) 盖住桌宠");
        assert!(y >= 0 && y + 520 <= 1080, "px={px} 纵向出屏 y={y}");
    }
}

#[test]
fn initial_height_follows_dpi_and_monitor() {
    assert_eq!(initial_height(1080, 1.0), HEIGHT as u32);
    assert_eq!(
        initial_height(1080, 1.5),
        (HEIGHT as f64 * 1.5).round() as u32
    );
    // 矮屏：让到「屏高 − 余量」
    assert_eq!(initial_height(500, 1.0), 500 - MON_MARGIN);
    // 再矮保下限
    assert_eq!(initial_height(200, 1.0), super::MIN_HEIGHT);
    // 显示器未就绪（全零）：不限高
    assert_eq!(initial_height(0, 1.0), HEIGHT as u32);
}

#[test]
fn initial_size_scales_both_axes() {
    assert_eq!(
        initial_size(2160, 2.0),
        (WIDTH as u32 * 2, HEIGHT as u32 * 2)
    );
    assert_eq!(initial_size(0, 1.0), (WIDTH as u32, HEIGHT as u32));
    // 高缩放撞屏高：宽照常放大，高让到「屏高 − 余量」
    assert_eq!(
        initial_size(1080, 2.0),
        (WIDTH as u32 * 2, 1080 - MON_MARGIN)
    );
}

#[test]
fn fail_retry_delay_backs_off_and_is_capped() {
    // 起始 100ms，逐次翻倍，封顶取帧超时退避时长；连续失败次数极大也不溢出
    assert_eq!(fail_retry_delay(0), Duration::from_millis(100));
    assert_eq!(fail_retry_delay(1), Duration::from_millis(200));
    assert_eq!(fail_retry_delay(4), Duration::from_millis(1600));
    assert_eq!(fail_retry_delay(5), Duration::from_millis(STALL_BACKOFF_MS));
    assert_eq!(
        fail_retry_delay(u32::MAX),
        Duration::from_millis(STALL_BACKOFF_MS)
    );
    // 封顶之前逐次变长；到顶之后恒为封顶值
    for streak in 0..5 {
        assert!(
            fail_retry_delay(streak) < fail_retry_delay(streak + 1),
            "streak={streak} 退避没有变长"
        );
    }
    for streak in 5..40 {
        assert_eq!(
            fail_retry_delay(streak),
            Duration::from_millis(STALL_BACKOFF_MS)
        );
    }
}
