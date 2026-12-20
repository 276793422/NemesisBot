//! 离屏皮肤预览导出：build() 出顶点 → JSON → tools/render_preview.py 光栅化 PNG。
//! 用法：cargo run --example dump_skin -- [scheme索引] [输出.json]
//! 不启动 GUI/wgpu，纯模型层装配 + 软件投影，供快速目检皮肤造型与动画姿势。

use desktop_pet::model::{build, Pose, View};
use desktop_pet::skins;

fn pose(t: f32, moving: bool, walk_phase: f32, sit: f32) -> Pose {
    Pose {
        t,
        walk_phase,
        moving,
        sit,
        gaze: (0.15, 0.05),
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
        alt_from: desktop_pet::model::AltShape::Robot,
        alt_to: desktop_pet::model::AltShape::Robot,
        morph: 0.0,
        veh_yaw: 0.0,
        work: 0.0,
        work_drop: 5.6,
        dance: 0.0,
        dance_style: desktop_pet::model::DanceStyle::Disco,
        dance_beat: 0.0,
        sleep_fx: 0.0,
        sleep_phase: 0.0,
        joint_ovr: [(0, 0.0, 0.0); 4],
    }
}

fn main() {
    let idx: usize = std::env::args()
        .nth(1)
        .and_then(|a| a.parse().ok())
        .unwrap_or(12);
    let out_path = std::env::args()
        .nth(2)
        .unwrap_or_else(|| "renders/skin_preview.json".into());
    let skin = &skins::all()[idx.min(skins::all().len() - 1)];
    let view = View {
        w: 460.0,
        h: 640.0,
        u: 17.0,
    };

    let frames: Vec<(&str, Pose)> = vec![
        ("idle", pose(0.6, false, 0.0, 0.0)),
        ("walk", pose(0.0, true, 1.2, 0.0)),
        ("sit", pose(0.3, false, 0.0, 1.0)),
        ("wave", {
            let mut p = pose(0.4, false, 0.0, 0.0);
            p.over = Some(("wave".into(), 0.5));
            p
        }),
        ("dance", {
            let mut p = pose(2.05, false, 0.0, 0.0);
            p.dance = 2.05;
            p.dance_beat = 3.1;
            p
        }),
    ];

    let mut json = format!(
        "{{\"skin\":\"{}\",\"w\":{},\"h\":{},\"frames\":[",
        skin.name, view.w, view.h
    );
    for (name, p) in &frames {
        let verts = build(skin, &skin.colors, &skin.appearance, p, &view);
        json.push_str(&format!("{{\"name\":\"{name}\",\"verts\":["));
        for v in &verts {
            let q = |x: f32| {
                if x.abs() < 1e-6 {
                    "0".into()
                } else {
                    format!("{x:.5}")
                }
            };
            json.push_str(&format!(
                "[{},{},{},{},{},{},{}],",
                q(v.pos[0]),
                q(v.pos[1]),
                q(v.pos[2]),
                q(v.col[0]),
                q(v.col[1]),
                q(v.col[2]),
                q(v.col[3]),
            ));
        }
        json.push_str("]},");
    }
    json.push_str("]}");
    std::fs::write(&out_path, json).expect("write json");
    println!("已导出 {} 顶点预览 → {out_path}", skin.name);
}
