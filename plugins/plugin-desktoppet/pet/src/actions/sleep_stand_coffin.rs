//! 立棺睡眠特效（特效三）：故事线相位包 + 根矩阵 + 五板箱棺道具。

use crate::model::{BoxDef, Pose, TriJ};
use crate::skins::jiangshi::{JS_CINNABAR, JS_TALISMAN};
use glam::{Mat4, Vec3};

/// 立棺睡眠特效（特效三）时间轴（秒）——用户钦定流程：①原地跳起(0..0.55)
/// →②五块棺材板从上下左右后五个方向错拍飞入，围成竖直箱棺正好把站着的
/// 僵尸装进去(0.55..1.65)→③闭眼+双手放下(1.65..2.15)→④棺材盖从镜头方向
/// （前面）飞来贴住棺材正面、完全遮住僵尸，盖上三张黄符箓(2.15..2.75)
/// →⑤静睡(SC_ALL)。全程站立不躺。唤醒=击穿段(SC_ALL..+0.5：双手抬起
/// 打穿盖板——盖板不动，板面出现两个洞、马蹄袖+手穿出洞外)+盖板自行
/// 飞走段(+0.5..SC_END：整体上飘淡出，不是手打飞的)；随后故事钟跳回
/// SC_JUMP 倒放散板。全程无 t 依赖项（僵尸直挺挺不动）——击穿末态与
/// SC_JUMP 逐位一致，倒放接缝零闪跳。
pub const SC_ALL: f32 = 3.4;
/// 唤醒击穿段时长（盖板静止、双手抬起穿出两个洞）
pub const SC_PUNCH: f32 = 0.5;
/// 立棺总时长（= SC_ALL + SC_PUNCH 击穿 + 0.5 盖板自行飞走）
pub const SC_END: f32 = SC_ALL + SC_PUNCH + 0.5;
/// 唤醒倒放起点 = 五板围好、手未放下、盖未飞来——与击穿末态逐位一致
pub const SC_JUMP: f32 = 1.65;
/// 闭眼+双手放下段起点（anim 眨眼门控同源：<SC_HANDS 眼睛睁着）
pub const SC_HANDS: f32 = 1.65;

/// 立棺故事线相位包（root_stand_coffin / jiangshi_cover /
/// build_stand_coffin 共用唯一事实来源）。
pub(crate) struct StandCoffinFx {
    /// 原地跳起高度（u）
    pub(crate) hop: f32,
    /// 五板飞入进度 0..1（ease-out；出场点在窗外，飞入无穿帮）
    pub(crate) bottom: f32,
    pub(crate) left: f32,
    pub(crate) right: f32,
    pub(crate) back: f32,
    pub(crate) top: f32,
    /// 双手放下 0..1（1.65..2.15；击穿段被 punch 抵回前伸）
    pub(crate) hands: f32,
    /// 盖板飞入位移 0..1（2.15..2.75，从镜头方向 z+34 → z+4.5）
    pub(crate) lid_in: f32,
    /// 盖板组淡入 alpha（飞入前 40% 完成，z 向位移无屏移必须靠淡入）
    pub(crate) lid_a: f32,
    /// 击穿 0..1（SC_ALL..+0.5，唤醒专用：双手抬起打穿盖板）
    pub(crate) punch: f32,
    /// 盖板两个破洞 0..1（punch 中段双手触板时浮现）
    pub(crate) holes: f32,
    /// 盖板自行飞走 0..1（SC_ALL+0.5..SC_END：上飘 9u+淡出）
    pub(crate) lid_out: f32,
}

pub(crate) fn stand_coffin_phases(et: f32) -> StandCoffinFx {
    let ss = |a: f32, b: f32| {
        let u = ((et - a) / (b - a)).clamp(0.0, 1.0);
        u * u * (3.0 - 2.0 * u)
    };
    let eo = |k: f32| 1.0 - (1.0 - k).powi(3); // ease-out cubic（飞入减速落位）
    StandCoffinFx {
        hop: if et < 0.55 {
            4.5 * (std::f32::consts::PI * (et / 0.55).clamp(0.0, 1.0)).sin()
        } else {
            0.0
        },
        bottom: eo(ss(0.55, 1.05)),
        left: eo(ss(0.70, 1.20)),
        right: eo(ss(0.85, 1.35)),
        back: eo(ss(1.00, 1.50)),
        top: eo(ss(1.15, 1.65)),
        hands: ss(SC_HANDS, 2.15),
        lid_in: eo(ss(2.15, 2.75)),
        lid_a: ss(2.15, 2.45),
        punch: eo(ss(SC_ALL, SC_ALL + SC_PUNCH)),
        holes: ss(SC_ALL + 0.15, SC_ALL + 0.30),
        lid_out: ss(SC_ALL + SC_PUNCH, SC_END),
    }
}

/// 立棺睡眠根矩阵（特效三）：原地站立（跳起 hop 由故事线驱动），无位移
/// 无缩放无 t 项——僵尸直挺挺站在箱棺里（击穿末态与 SC_JUMP 倒放起点
/// 逐位一致，接缝零闪跳）；五板围棺/盖板遮脸全在 build_stand_coffin。
/// 经 SLEEP_FX 注册表（root 字段）由 sleep_root 分发。
pub(crate) fn root_stand_coffin(p: &Pose) -> Mat4 {
    let fx = stand_coffin_phases(p.sleep_phase.abs());
    Mat4::from_translation(Vec3::new(0.0, fx.hop, 0.0))
}

/// 立棺道具（僵尸睡眠特效三，用户钦定流程）：五块棺材板从上下左右后五个
/// 方向错拍飞入，围成竖直箱棺（内腔恰容站立的僵尸：宽 ±5.5 容垂手、深
/// ±4 容 8³ 头、高 37.5 容花翎）；闭眼放下后盖板从镜头方向飞来贴住正面
/// 完全遮人（盖板面 z4.8 > 头前 4.58，深度遮挡天然成立），贴三张黄符箓。
/// 唤醒击穿段：盖板不动、板面浮现两个圆破洞（深色十二边形补丁贴板前脸、
/// 马蹄袖穿出洞外 z+11 更近），随后盖板整体上飘 9u 淡出"自行飞走"。
/// 相位与 root_stand_coffin / jiangshi_cover 共用 stand_coffin_phases；
/// 门控绑定皮肤（build() 处 sleep_fx>=1.5 才调用）。
///
/// 造型（用户草图钦定，v0.3.10b）：梯形箱棺**上宽下窄**+拱顶——侧壁 roll
/// ±0.081（脚 ±7 → 顶 ±10），顶沿双斜板拼拱（端 37.5 → 峰 38.5），背板与
/// 盖板用三角面板拼出同款梯形拱顶剪影（方块拼不出斜边轮廓）。旧版直筒
/// ±6.5 太窄——僵尸装进去四边顶死，草图里四周留有余量。
pub(crate) fn build_stand_coffin(p: &Pose) -> (Vec<BoxDef>, Vec<TriJ>, Mat4) {
    let (mut boxes, mut tris) = (Vec::new(), Vec::new());
    if p.sleep_fx == 0.0 || p.sleep_phase == 0.0 || p.sleep_fx < 1.5 {
        return (boxes, tris, Mat4::IDENTITY);
    }
    let fx = stand_coffin_phases(p.sleep_phase.abs());
    if fx.bottom < 0.01 {
        return (boxes, tris, Mat4::IDENTITY); // 第一块板还没起飞
    }
    let wood = [0.56, 0.20, 0.13]; // 红木主色（照躺棺配色，用户钦定红木系）
    let wood_hi = [0.64, 0.26, 0.16]; // 红木亮面
    let wood_dk = [0.34, 0.11, 0.07]; // 深红棕（底板）
    let gold = [0.86, 0.70, 0.32]; // 盖头金线
    let hole = [0.07, 0.05, 0.04]; // 盖板破洞（近黑褐）
    let mut bbox =
        |x: f32, y: f32, z: f32, hx: f32, hy: f32, hz: f32, col: [f32; 3], roll: f32, a: f32| {
            if a > 0.003 {
                boxes.push(BoxDef {
                    pivot: Vec3::new(x, y, z),
                    offset: Vec3::ZERO,
                    half: Vec3::new(hx, hy, hz),
                    yaw: 0.0,
                    pitch: 0.0,
                    roll,
                    col,
                    a,
                });
            }
        };
    // 梯形拱顶剪影面板（背板/盖板共用）：底 ±wb、肩 ±wt、拱峰 (0, apex)，
    // 3 个三角拼 5 边形；z 无屏移只进深度键，面板即剪影本体
    let gable = |tris: &mut Vec<TriJ>, wb: f32, wt: f32, yt: f32, apex: f32, z: f32, a: f32| {
        let (bl, br) = (Vec3::new(-wb, 0.0, z), Vec3::new(wb, 0.0, z));
        let (tr, tl) = (Vec3::new(wt, yt, z), Vec3::new(-wt, yt, z));
        let tm = Vec3::new(0.0, apex, z);
        for pts in [[bl, br, tr], [bl, tr, tm], [bl, tm, tl]] {
            tris.push(TriJ {
                m: Mat4::IDENTITY,
                pts,
                col: wood,
                a,
            });
        }
    };
    let lerp1 = |s: f32, e: f32, k: f32| s + (e - s) * k;
    // —— 五板飞入（出场点全在窗外，飞入即现身不穿帮；侧壁带梯形 roll 归位） ——
    let k = fx.bottom; // 底板：脚下钻出（顶面 y0 托脚），加宽接住侧壁脚 ±7.5
    bbox(
        0.0,
        lerp1(-14.0, -0.5, k),
        0.0,
        7.5,
        0.5,
        5.0,
        wood_dk,
        0.0,
        1.0,
    );
    let wall_roll = 3.0f32.atan2(37.0); // 侧壁斜率：脚 ±7 → 顶 ±10（上宽下窄）
    let k = fx.left; // 左壁：左侧飞来，roll 从飞行倾角收到梯形斜率
    bbox(
        lerp1(-32.0, -8.5, k),
        19.0,
        0.0,
        0.5,
        18.56,
        5.0,
        wood_hi,
        lerp1(-0.35, wall_roll, k),
        1.0,
    );
    let k = fx.right; // 右壁：镜像
    bbox(
        lerp1(32.0, 8.5, k),
        19.0,
        0.0,
        0.5,
        18.56,
        5.0,
        wood_hi,
        lerp1(0.35, -wall_roll, k),
        1.0,
    );
    let k = fx.back; // 背板：身后浮现（z 向位移无屏移——梯形面板淡入）
    {
        let mut bk = Vec::new();
        // 外剪影略大于墙内脸防缝隙；顶收进盖板轮廓之后（wt 9.6/峰 38.2
        // 藏在盖板肩线+拱顶板带后面，否则上角探出楔形红块——w 帧实证）
        gable(&mut bk, 7.6, 9.6, 37.0, 38.2, -4.5, k);
        let slide = Mat4::from_translation(Vec3::new(0.0, 0.0, lerp1(-25.5, 0.0, k)));
        for mut t in bk {
            t.m = slide;
            tris.push(t);
        }
    }
    let k = fx.top; // 拱顶：两块预制斜板成组落下（端 37.5 → 峰 39.0，升 1/跨 10.55）；
                    // 板长 5.55 盖过墙顶外角（±10.5）且两板过中线各重叠 0.55——端面斜切
                    // 恰好相接仍会留 V 形顶心缝（w 帧实证），必须重叠才无缝
    let arc_roll = 1.0f32.atan2(10.55);
    let arc_y = lerp1(48.0, 38.0, k);
    bbox(-5.0, arc_y, 0.0, 5.55, 0.5, 5.0, wood_hi, arc_roll, 1.0);
    bbox(5.0, arc_y, 0.0, 5.55, 0.5, 5.0, wood_hi, -arc_roll, 1.0);
    // —— 盖板组（梯形拱顶面板+金线+三符+二圆洞）：飞入 2.15..2.75（前 40%
    //     淡入），击穿段静止，SC_ALL+0.5 起上飘 9u 淡出自飞走 ——
    let lid_a = fx.lid_a * (1.0 - fx.lid_out);
    if lid_a > 0.003 {
        let ly = lerp1(22.0, 19.0, fx.lid_in) + 9.0 * fx.lid_out;
        let lz = lerp1(34.0, 4.8, fx.lid_in); // 面板面 4.8 > 头前最凸 4.58（遮人）
                                              // 面板飞行 = 烘焙终位坐标 + 平移矩阵（三角 pts 不逐帧重算）
        let fly = Mat4::from_translation(Vec3::new(0.0, ly - 19.0, lz - 4.8));
        {
            let mut lp = Vec::new();
            gable(&mut lp, 6.9, 9.4, 37.0, 38.6, 4.8, lid_a); // 内收 0.5：壁/拱沿框边
            for mut t in lp {
                t.m = fly;
                tris.push(t);
            }
        }
        bbox(0.0, ly + 3.0, lz + 0.06, 4.6, 0.35, 0.06, gold, 0.0, lid_a); // 盖头金线
                                                                           // 击破洞×2（击穿位 ±3.9 y≈21.5 正对拳头，贴板前脸 4.82，马蹄袖
                                                                           // 从洞里穿出 z+11 更近）：锯齿撕裂缘——木板被拳头凿穿沿木纹裂开，
                                                                           // 轮廓不规则+洞缘外翻木茬刺；光滑圆洞读作"盖章"太假（用户钦定）
        let ha = fx.holes * lid_a;
        if ha > 0.003 {
            const SEG: usize = 12;
            // 半径抖动表：长短交错成锯齿轮廓；i=6 指向棺内（符箓侧）收
            // 最小，连同内侧短刺把尖端挡在符右缘 1.5 之外（1.96）
            const RAG: [f32; SEG] = [
                1.0, 0.72, 0.9, 0.58, 0.98, 0.7, 0.6, 0.66, 1.0, 0.68, 0.92, 0.6,
            ];
            // 木茬刺：每 2 扇区一根，长度抖动（i=0/2/4/6/8/10 → 角 0°..300°）
            const SPK: [f32; 6] = [0.72, 0.5, 0.66, 0.5, 0.74, 0.45];
            let (r, hz, cy) = (2.4f32, 4.82f32, ly + 2.5);
            let splint = [0.21f32, 0.15, 0.11]; // 翻茬暗褐（洞色提亮，字面量保证测试逐位相等）
            for sx in [-3.9f32, 3.9] {
                // 洞体：半径沿 RAG 抖动的不规则 fan
                for i in 0..SEG {
                    let (a1, a2) = (
                        i as f32 * std::f32::consts::TAU / SEG as f32,
                        (i + 1) as f32 * std::f32::consts::TAU / SEG as f32,
                    );
                    tris.push(TriJ {
                        m: fly,
                        pts: [
                            Vec3::new(sx, cy, hz),
                            Vec3::new(sx + r * RAG[i] * a1.cos(), cy + r * RAG[i] * a1.sin(), hz),
                            Vec3::new(
                                sx + r * RAG[(i + 1) % SEG] * a2.cos(),
                                cy + r * RAG[(i + 1) % SEG] * a2.sin(),
                                hz,
                            ),
                        ],
                        col: hole,
                        a: ha,
                    });
                }
                // 木茬刺：根在洞缘（半径略内收）、尖沿径向外翻——tip 微凸
                // 向相机（4.86）读作翘起的木刺；朱砂前脸 4.92 仍在其上
                for (k, &i) in [0usize, 2, 4, 6, 8, 10].iter().enumerate() {
                    let am = i as f32 * std::f32::consts::TAU / SEG as f32;
                    let (rb, tip) = (RAG[i] * r - 0.25, RAG[i] * r + SPK[k]);
                    tris.push(TriJ {
                        m: fly,
                        pts: [
                            Vec3::new(sx + rb * (am - 0.18).cos(), cy + rb * (am - 0.18).sin(), hz),
                            Vec3::new(sx + rb * (am + 0.18).cos(), cy + rb * (am + 0.18).sin(), hz),
                            Vec3::new(sx + tip * am.cos(), cy + tip * am.sin(), hz + 0.04),
                        ],
                        col: splint,
                        a: ha,
                    });
                }
            }
        }
        // 黄符箓×3（中 1 大 2 小：黄纸+朱砂竖纹——照额前黄符配色）
        let mut tal = |dy: f32, tx: f32, hw: f32, hh: f32| {
            bbox(
                tx,
                ly + dy,
                lz + 0.06,
                hw,
                hh,
                0.06,
                JS_TALISMAN,
                0.0,
                lid_a,
            );
            bbox(
                tx,
                ly + dy,
                lz + 0.12,
                0.16,
                hh * 0.62,
                0.02,
                JS_CINNABAR,
                0.0,
                lid_a,
            );
        };
        tal(3.0, 0.0, 1.5, 2.2);
        tal(-8.0, -4.2, 1.0, 1.6);
        tal(-8.0, 4.2, 1.0, 1.6);
    }
    (boxes, tris, Mat4::IDENTITY)
}
