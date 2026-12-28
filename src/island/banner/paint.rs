//! 如果程序坞尚未缓存来源图标，复用原消息图形生成一份静态缩略图。
use crate::{gfx, island::api::BannerKind};
use tiny_skia::{FillRule, Paint, Path, PathBuilder, Pixmap, Transform};

type Ink = (u8, u8, u8, u8);
fn ink((r, g, b, a): Ink) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8(b, g, r, a);
    p
}

fn polygon(points: &[(f32, f32)]) -> Path {
    let mut path = PathBuilder::new();
    path.move_to(points[0].0, points[0].1);
    for &(x, y) in &points[1..] {
        path.line_to(x, y);
    }
    path.close();
    path.finish().unwrap()
}

fn circle(x: f32, y: f32, r: f32) -> Path {
    PathBuilder::from_circle(x, y, r).unwrap()
}

/// 为顶栏保留双倍像素密度。缓存按消息身份复用，缩放和动效由胶囊负责。
pub(super) fn fallback(kind: BannerKind) -> Pixmap {
    use BannerKind::*;
    let mut icon = Pixmap::new(42, 42).unwrap();
    let tf = Transform::identity();
    let color = match kind {
        WeChat => (6, 181, 93, 255),
        QQ => (30, 148, 221, 255),
        Telegram => (28, 158, 215, 255),
        Mail => (66, 107, 220, 255),
        WeCom => (37, 118, 229, 255),
        DingTalk => (19, 141, 251, 255),
        Feishu => (33, 153, 178, 255),
        Other => (99, 105, 168, 255),
    };
    let white = (255, 255, 255, 255);
    let mut shape = |path: Path, c: Ink, transform: Transform| {
        icon.fill_path(&path, &ink(c), FillRule::Winding, transform, None)
    };
    shape(gfx::rrect(0., 0., 42., 42., 12.).unwrap(), color, tf);
    match kind {
        WeChat => {
            for (i, (x, y, r)) in [(17., 17., 11.), (26., 25., 9.)].into_iter().enumerate() {
                let bubble = tf.pre_translate(x, y).pre_scale(1., 0.84);
                if i == 1 {
                    shape(circle(0., 0., r + 1.), color, bubble);
                }
                shape(circle(0., 0., r), white, bubble);
                let tail = if i == 0 { -1. } else { 1. };
                shape(
                    polygon(&[
                        (tail * r * 0.72, r * 0.5),
                        (tail * r * 0.8, r * 1.04),
                        (tail * r * 0.23, r * 0.79),
                    ]),
                    white,
                    bubble,
                );
                for k in [-0.36, 0.36] {
                    shape(circle(k * r, -1.6, 1.35), color, bubble);
                }
            }
        }
        WeCom => {
            shape(circle(20., 20., 14.), white, tf);
            shape(polygon(&[(13., 26.), (9., 35.), (22., 29.)]), white, tf);
            shape(
                polygon(&[(10., 18.), (17., 21.), (29., 13.), (18., 27.)]),
                color,
                tf,
            );
            shape(circle(29., 22., 4.), (255, 191, 47, 255), tf);
        }
        DingTalk => shape(
            polygon(&[
                (5., 8.),
                (37., 14.),
                (25., 26.),
                (29., 26.),
                (16., 37.),
                (20., 26.),
                (15., 25.),
                (12., 21.),
                (23., 21.),
                (10., 18.),
                (8., 14.),
                (25., 17.),
                (7., 12.),
            ]),
            white,
            tf,
        ),
        Feishu => {
            shape(
                polygon(&[(5., 14.), (22., 20.), (36., 8.), (29., 23.), (12., 25.)]),
                white,
                tf,
            );
            shape(
                polygon(&[(12., 27.), (30., 25.), (21., 34.)]),
                (126, 239, 197, 255),
                tf,
            );
        }
        Telegram => shape(
            polygon(&[
                (5., 20.),
                (36., 8.),
                (30., 34.),
                (19., 26.),
                (14., 30.),
                (14., 24.),
                (29., 13.),
                (12., 22.),
            ]),
            white,
            tf,
        ),
        Mail => {
            shape(gfx::rrect(6., 12., 30., 21., 3.).unwrap(), white, tf);
            shape(polygon(&[(6., 12.), (21., 24.), (36., 12.)]), color, tf);
        }
        QQ => {
            shape(gfx::rrect(10., 5., 22., 31., 11.).unwrap(), white, tf);
            shape(
                gfx::rrect(8., 21., 26., 3.5, 1.7).unwrap(),
                (226, 65, 73, 255),
                tf,
            );
            for x in [17., 25.] {
                shape(circle(x, 14., 1.6), color, tf);
            }
            shape(
                gfx::rrect(16., 17., 10., 2.8, 1.4).unwrap(),
                (249, 163, 28, 255),
                tf,
            );
        }
        Other => {
            shape(circle(21., 31., 3.), white, tf);
            shape(gfx::rrect(12., 9., 18., 21., 9.).unwrap(), white, tf);
            shape(gfx::rrect(9., 26., 24., 4., 2.).unwrap(), white, tf);
        }
    }
    icon
}
