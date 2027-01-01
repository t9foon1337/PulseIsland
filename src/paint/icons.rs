use std::sync::LazyLock;
use tiny_skia::{LineCap, LineJoin, Path, PathBuilder, Stroke, Transform};

// A 24-unit viewbox, one fill per symbol. Separate inner contours punch out
// the background, so holes stay transparent through fades and over artwork.
pub(super) fn path(key: &str) -> Option<&'static Path> {
    macro_rules! icon {
        ($draw:expr) => {{
            static PATH: LazyLock<Path> = LazyLock::new(|| {
                let mut b = PathBuilder::new();
                let draw: fn(&mut PathBuilder) = $draw;
                draw(&mut b);
                b.finish().unwrap()
            });
            &*PATH
        }};
    }

    Some(match key {
        "\u{e768}" | "play" => icon!(|p| wedge(p, 3.25, 20.75, 10.)),
        "pause" => icon!(|p| {
            bar(p, 3., 2., 6.5, 20.);
            bar(p, 14.5, 2., 6.5, 20.);
        }),
        "\u{e892}" => icon!(|p| {
            bar(p, 1., 2., 4.5, 20.);
            wedge(p, 23., 7., 10.);
        }),
        "\u{e893}" => icon!(|p| {
            wedge(p, 1., 17., 10.);
            bar(p, 18.5, 2., 4.5, 20.);
        }),
        "\u{eb51}" => icon!(|p| heart(p, false)),
        "\u{eb52}" => icon!(|p| heart(p, true)),
        "\u{e718}" => icon!(|p| pin(p, false)),
        "\u{e77a}" => icon!(|p| pin(p, true)),
        "\u{e713}" => icon!(gear),
        "\u{e74f}" => icon!(|p| speaker(p, true)),
        "\u{e767}" | "volume" => icon!(|p| speaker(p, false)),
        "\u{e70e}" => icon!(|p| line(p, &[(3.5, 16.), (12., 8.), (20.5, 16.)], 4.3)),
        "\u{e70d}" => icon!(|p| line(p, &[(3.5, 8.), (12., 16.), (20.5, 8.)], 4.3)),
        "\u{e76b}" => icon!(|p| line(p, &[(16., 3.5), (8., 12.), (16., 20.5)], 4.3)),
        "\u{e76c}" => icon!(|p| line(p, &[(8., 3.5), (16., 12.), (8., 20.5)], 4.3)),
        "\u{e72b}" => icon!(back),
        "\u{e72c}" => icon!(refresh),
        "\u{e8d6}" | "wave" => icon!(|p| {
            for (i, h) in [5., 14., 22., 11., 5.].into_iter().enumerate() {
                bar(p, 0.8 + i as f32 * 4.8, 12. - h / 2., 3.2, h);
            }
        }),
        "\u{e8b1}" => icon!(shuffle),
        "repeat" => icon!(repeat),
        "repeat-one" => icon!(|p| {
            repeat(p);
            // Flat caps leave a clear gap to the arrows even below 20 px.
            p.move_to(9.1, 10.1);
            p.line_to(12., 8.45);
            p.line_to(13.9, 8.45);
            p.line_to(13.9, 15.55);
            p.line_to(11.45, 15.55);
            p.line_to(11.45, 11.25);
            p.line_to(9.9, 12.1);
            p.close();
        }),
        "search" => icon!(|p| {
            p.push_circle(10., 10., 8.8);
            p.push_circle(10., 10., 5.4);
            line(p, &[(17.3, 17.3), (21., 21.)], 3.8);
        }),
        "\u{e77b}" => icon!(|p| {
            p.push_circle(12., 6.5, 5.5);
            p.move_to(2., 20.);
            p.cubic_to(2., 11., 22., 11., 22., 20.);
            p.quad_to(22., 22.5, 19.5, 22.5);
            p.line_to(4.5, 22.5);
            p.quad_to(2., 22.5, 2., 20.);
            p.close();
        }),
        "people" => icon!(|p| {
            p.push_circle(8.5, 7., 4.5);
            p.push_circle(18., 7.5, 3.4);
            p.move_to(0.8, 19.5);
            p.cubic_to(0.8, 10.8, 16.2, 10.8, 16.2, 19.5);
            p.quad_to(16.2, 21.5, 14., 21.5);
            p.line_to(3., 21.5);
            p.quad_to(0.8, 21.5, 0.8, 19.5);
            p.close();
            p.move_to(15.7, 13.);
            p.quad_to(23.3, 11.5, 23.3, 18.);
            p.quad_to(23.3, 20., 21., 20.);
            p.line_to(18.2, 20.);
            p.quad_to(18.2, 15.5, 15.7, 13.);
            p.close();
        }),
        "\u{e93c}" => icon!(|p| {
            spark(p, 9.5, 13.5, 9.);
            spark(p, 19., 5., 4.5);
        }),
        "\u{e7f5}" => icon!(|p| {
            block(p, 3., 1., 18., 22., 4.);
            p.push_circle(12., 6., 2.);
            p.push_circle(12., 15., 5.4);
            p.push_circle(12., 15., 2.4);
        }),
        "\u{e770}" | "bell" => icon!(bell),
        "\u{ecaa}" => icon!(music),
        "\u{e74d}" => icon!(trash),
        "\u{e70f}" => icon!(pencil),
        "\u{e73e}" => icon!(|p| line(p, &[(3., 12.5), (9., 18.5), (21., 5.5)], 4.1)),
        "\u{e710}" => icon!(|p| cross(p, 12., 12., 10., false)),
        "close" => icon!(|p| cross(p, 12., 12., 11.5, true)),
        "lists" => icon!(|p| {
            for y in [5., 12., 19.] {
                p.push_circle(3.5, y, 2.5);
                bar(p, 8., y - 2., 15., 4.);
            }
        }),
        "lyrics" => icon!(lyrics),
        "queue" => icon!(|p| {
            wedge(p, 1., 10.5, 6.5);
            for y in [3., 10., 17.] {
                bar(p, 12., y, 11., 4.);
            }
        }),
        "mixer" => icon!(mixer),
        "calendar" => icon!(calendar),
        "journal" => icon!(|p| {
            block(p, 2.5, 1., 19., 22., 4.);
            bar(p, 6., 3.5, 2., 17.);
            bar(p, 10.5, 6., 8.5, 2.7);
            bar(p, 10.5, 11., 6., 2.7);
        }),
        "bookmark" => icon!(|p| {
            p.move_to(4., 5.);
            p.quad_to(4., 1., 8., 1.);
            p.line_to(16., 1.);
            p.quad_to(20., 1., 20., 5.);
            p.line_to(20., 21.);
            p.quad_to(20., 24., 17.5, 22.);
            p.line_to(12., 17.5);
            p.line_to(6.5, 22.);
            p.quad_to(4., 24., 4., 21.);
            p.close();
        }),
        "timer" => icon!(|p| {
            bar(p, 8., 0.5, 8., 3.);
            p.push_circle(12., 14., 9.5);
            line(p, &[(11., 15.), (15.5, 10.5)], 3.4);
        }),
        "karaoke" => icon!(microphone),
        "headphones" => icon!(headphones),
        "history" => icon!(history),
        _ => return None,
    })
}

fn block(p: &mut PathBuilder, x: f32, y: f32, w: f32, h: f32, r: f32) {
    p.move_to(x + r, y);
    p.line_to(x + w - r, y);
    p.quad_to(x + w, y, x + w, y + r);
    p.line_to(x + w, y + h - r);
    p.quad_to(x + w, y + h, x + w - r, y + h);
    p.line_to(x + r, y + h);
    p.quad_to(x, y + h, x, y + h - r);
    p.line_to(x, y + r);
    p.quad_to(x, y, x + r, y);
    p.close();
}

fn bar(p: &mut PathBuilder, x: f32, y: f32, w: f32, h: f32) {
    block(p, x, y, w, h, w.min(h) / 2.);
}

fn line(p: &mut PathBuilder, points: &[(f32, f32)], width: f32) {
    let mut b = PathBuilder::new();
    b.move_to(points[0].0, points[0].1);
    for &(x, y) in &points[1..] {
        b.line_to(x, y);
    }
    let stroke = Stroke {
        width,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };
    p.push_path(&b.finish().unwrap().stroke(&stroke, 2.).unwrap());
}

fn wedge(p: &mut PathBuilder, base: f32, tip: f32, h: f32) {
    let d = (tip - base) * 0.2;
    p.move_to(base, 12. - h * 0.73);
    p.cubic_to(
        base,
        12. - h,
        base + d * 0.5,
        12. - h * 1.15,
        base + d,
        12. - h * 0.93,
    );
    p.line_to(tip - d * 0.6, 12. - h * 0.22);
    p.quad_to(tip + d * 0.6, 12., tip - d * 0.6, 12. + h * 0.22);
    p.line_to(base + d, 12. + h * 0.93);
    p.cubic_to(
        base + d * 0.5,
        12. + h * 1.15,
        base,
        12. + h,
        base,
        12. + h * 0.73,
    );
    p.close();
}

fn heart(p: &mut PathBuilder, liked: bool) {
    p.move_to(12., 5.25);
    p.cubic_to(8., 0., 1., 2.5, 1., 9.);
    p.cubic_to(1., 14., 6., 18., 10.7, 21.4);
    p.quad_to(12., 22.4, 13.3, 21.4);
    p.cubic_to(18., 18., 23., 14., 23., 9.);
    p.cubic_to(23., 2.5, 16., 0., 12., 5.25);
    p.close();
    if !liked {
        p.move_to(12., 10.);
        p.cubic_to(8.8, 4.9, 4.6, 5.1, 4.6, 9.);
        p.cubic_to(4.6, 12., 8., 15., 12., 18.);
        p.cubic_to(16., 15., 19.4, 12., 19.4, 9.);
        p.cubic_to(19.4, 5.1, 15.2, 4.9, 12., 10.);
        p.close();
    }
}

fn pin(p: &mut PathBuilder, pinned: bool) {
    let mut b = PathBuilder::new();
    b.move_to(7., 1.5);
    b.line_to(17., 1.5);
    b.cubic_to(20., 1.5, 20., 5.5, 17., 5.5);
    b.line_to(16.5, 5.5);
    b.line_to(17.5, 11.);
    b.quad_to(23., 16., 18.5, 16.);
    b.line_to(13.5, 16.);
    b.quad_to(12., 30., 10.5, 16.);
    b.line_to(5.5, 16.);
    b.quad_to(1., 16., 6.5, 11.);
    b.line_to(7.5, 5.5);
    b.line_to(7., 5.5);
    b.cubic_to(4., 5.5, 4., 1.5, 7., 1.5);
    b.close();
    let shape = b.finish().unwrap();
    if pinned {
        p.push_path(&shape);
    } else {
        p.push_path(
            &shape
                .transform(Transform::from_rotate_at(45., 10., 11.))
                .unwrap(),
        );
    }
}

fn gear(p: &mut PathBuilder) {
    for i in 0..8 {
        let (s, c) = (i as f32 * std::f32::consts::FRAC_PI_4).sin_cos();
        let x = |a: f32, b: f32| 12. + a * c - b * s;
        let y = |a: f32, b: f32| 12. + a * s + b * c;
        if i == 0 {
            p.move_to(x(8.4, -2.7), y(8.4, -2.7));
        } else {
            p.line_to(x(8.4, -2.7), y(8.4, -2.7));
        }
        p.line_to(x(10.6, -2.), y(10.6, -2.));
        p.quad_to(x(11.25, -1.8), y(11.25, -1.8), x(11.25, -1.), y(11.25, -1.));
        p.line_to(x(11.25, 1.), y(11.25, 1.));
        p.quad_to(x(11.25, 1.8), y(11.25, 1.8), x(10.6, 2.), y(10.6, 2.));
        p.line_to(x(8.4, 2.7), y(8.4, 2.7));
    }
    p.close();
    p.push_circle(12., 12., 4.25);
}

fn cross(p: &mut PathBuilder, x: f32, y: f32, radius: f32, diagonal: bool) {
    let mut b = PathBuilder::new();
    let w = radius * 0.2;
    let r = radius - w;
    b.move_to(x - w, y - w);
    for (u, v) in [(0., -1.), (1., 0.), (0., 1.), (-1., 0.)] {
        let (a, b0) = (x + u * r, y + v * r);
        b.line_to(a + v * w, b0 - u * w);
        b.cubic_to(
            a + (1.33 * u + v) * w,
            b0 + (1.33 * v - u) * w,
            a + (1.33 * u - v) * w,
            b0 + (1.33 * v + u) * w,
            a - v * w,
            b0 + u * w,
        );
        b.line_to(x + (u - v) * w, y + (u + v) * w);
    }
    b.close();
    let shape = b.finish().unwrap();
    if diagonal {
        p.push_path(
            &shape
                .transform(Transform::from_rotate_at(45., x, y))
                .unwrap(),
        );
    } else {
        p.push_path(&shape);
    }
}

fn speaker(p: &mut PathBuilder, muted: bool) {
    p.move_to(1., 9.5);
    p.quad_to(1., 7., 3.5, 7.);
    p.line_to(5., 7.);
    p.line_to(9.3, 3.3);
    p.quad_to(12., 1., 12., 4.5);
    p.line_to(12., 19.5);
    p.quad_to(12., 23., 9.3, 20.7);
    p.line_to(5., 17.);
    p.line_to(3.5, 17.);
    p.quad_to(1., 17., 1., 14.5);
    p.close();
    if muted {
        cross(p, 18.5, 12., 6.3, true);
    } else {
        for (x, h) in [(14., 3.3), (18., 7.3)] {
            p.move_to(x, 12. - h);
            p.cubic_to(x - 1., 10. - h, x + 1.5, 9.5 - h, x + 2.4, 11. - h);
            p.cubic_to(
                x + 5.8,
                12. - h * 0.5,
                x + 5.8,
                12. + h * 0.5,
                x + 2.4,
                13. + h,
            );
            p.cubic_to(x + 1.5, 14.5 + h, x - 1., 14. + h, x, 12. + h);
            p.cubic_to(x + 2.2, 12. + h * 0.5, x + 2.2, 12. - h * 0.5, x, 12. - h);
            p.close();
        }
    }
}

fn back(p: &mut PathBuilder) {
    p.move_to(2., 10.5);
    p.line_to(10., 2.5);
    p.cubic_to(12., 0.5, 15., 3.5, 13., 5.5);
    p.line_to(8.5, 10.);
    p.line_to(21., 10.);
    p.cubic_to(24., 10., 24., 14., 21., 14.);
    p.line_to(8.5, 14.);
    p.line_to(13., 18.5);
    p.cubic_to(15., 20.5, 12., 23.5, 10., 21.5);
    p.line_to(2., 13.5);
    p.quad_to(0.5, 12., 2., 10.5);
    p.close();
}

fn refresh(p: &mut PathBuilder) {
    p.move_to(19.6, 4.6);
    p.line_to(21., 3.2);
    p.quad_to(23., 1.2, 23., 4.2);
    p.line_to(23., 10.);
    p.quad_to(23., 11.5, 21.5, 11.5);
    p.line_to(15.7, 11.5);
    p.quad_to(12.7, 11.5, 14.7, 9.5);
    p.line_to(16.8, 7.4);
    p.cubic_to(12., 3., 5.3, 6., 5.3, 12.);
    p.cubic_to(5.3, 19.5, 15.1, 21.5, 18.3, 15.);
    p.cubic_to(19.5, 12.4, 23., 14., 22., 16.6);
    p.cubic_to(17., 27., 1.2, 23.5, 1.2, 12.);
    p.cubic_to(1.2, 2.3, 12., -2., 19.6, 4.6);
    p.close();
}

fn shuffle(p: &mut PathBuilder) {
    for y in [6., 18.] {
        p.move_to(17., y - 4.);
        p.quad_to(17., y - 6., 19., y - 4.5);
        p.line_to(23., y - 1.);
        p.quad_to(24., y, 23., y + 1.);
        p.line_to(19., y + 4.5);
        p.quad_to(17., y + 6., 17., y + 4.);
        if y == 6. {
            p.line_to(17., 8.);
            p.cubic_to(11., 8., 11., 20., 3., 20.);
            p.cubic_to(0., 20., 0., 16., 3., 16.);
            p.cubic_to(8., 16., 8., 4., 17., 4.);
        } else {
            p.line_to(17., 20.);
            p.quad_to(13., 20., 10.8, 16.6);
            p.line_to(13., 13.2);
            p.quad_to(15., 16., 17., 16.);
        }
        p.close();
    }
    p.move_to(3., 4.);
    p.quad_to(6.8, 4., 9.2, 7.4);
    p.line_to(7., 10.8);
    p.quad_to(5., 8., 3., 8.);
    p.cubic_to(0., 8., 0., 4., 3., 4.);
    p.close();
}

fn repeat(p: &mut PathBuilder) {
    let mut b = PathBuilder::new();
    b.move_to(1., 12.25);
    b.line_to(1., 10.25);
    b.cubic_to(1., 6.5, 4., 3.5, 7.75, 3.5);
    b.line_to(16.5, 3.5);
    b.line_to(16.5, 1.75);
    b.quad_to(16.5, -0.5, 18.5, 1.25);
    b.line_to(22.5, 4.25);
    b.quad_to(23.75, 5.25, 22.5, 6.25);
    b.line_to(18.5, 9.25);
    b.quad_to(16.5, 11., 16.5, 8.75);
    b.line_to(16.5, 7.);
    b.line_to(7.75, 7.);
    b.cubic_to(5.95, 7., 4.5, 8.45, 4.5, 10.25);
    b.line_to(4.5, 12.25);
    b.cubic_to(4.5, 14.6, 1., 14.6, 1., 12.25);
    b.close();
    let arrow = b.finish().unwrap();
    p.push_path(&arrow);
    p.push_path(
        &arrow
            .transform(Transform::from_rotate_at(180., 12., 12.))
            .unwrap(),
    );
}

fn spark(p: &mut PathBuilder, x: f32, y: f32, r: f32) {
    p.move_to(x, y - r);
    for (u, v) in [(0., -1.), (1., 0.), (0., 1.), (-1., 0.)] {
        p.cubic_to(
            x + (u * 0.35 - v * 0.3) * r,
            y + (v * 0.35 + u * 0.3) * r,
            x + (u * 0.3 - v * 0.35) * r,
            y + (v * 0.3 + u * 0.35) * r,
            x - v * r,
            y + u * r,
        );
    }
    p.close();
}

fn music(p: &mut PathBuilder) {
    p.move_to(6., 6.);
    p.quad_to(6., 4., 8., 3.7);
    p.line_to(19.5, 1.5);
    p.quad_to(22., 1., 22., 3.5);
    p.line_to(22., 16.);
    p.cubic_to(22., 21., 13., 22., 13., 17.);
    p.quad_to(13., 13., 18.5, 13.);
    p.line_to(18.5, 7.);
    p.line_to(9.5, 8.7);
    p.line_to(9.5, 18.5);
    p.cubic_to(9.5, 24., 1., 24.5, 1., 19.5);
    p.quad_to(1., 15.5, 6., 15.5);
    p.close();
}

fn trash(p: &mut PathBuilder) {
    p.move_to(4., 8.5);
    p.line_to(20., 8.5);
    p.line_to(19., 20.);
    p.quad_to(18.8, 23., 16., 23.);
    p.line_to(8., 23.);
    p.quad_to(5.2, 23., 5., 20.);
    p.close();
    bar(p, 8.25, 11., 2.5, 9.);
    bar(p, 13.25, 11., 2.5, 9.);
    p.move_to(4., 6.5);
    p.cubic_to(1., 6.5, 1., 3., 4., 3.);
    p.line_to(8., 3.);
    p.quad_to(8., 1., 10., 1.);
    p.line_to(14., 1.);
    p.quad_to(16., 1., 16., 3.);
    p.line_to(20., 3.);
    p.cubic_to(23., 3., 23., 6.5, 20., 6.5);
    p.close();
}

fn pencil(p: &mut PathBuilder) {
    p.move_to(2., 21.);
    p.line_to(3.5, 15.);
    p.line_to(13., 5.5);
    p.line_to(18.5, 11.);
    p.line_to(9., 20.5);
    p.line_to(3., 22.);
    p.quad_to(1.5, 22.5, 2., 21.);
    p.close();
    p.move_to(14.5, 4.);
    p.line_to(16., 2.5);
    p.quad_to(18., 0.5, 20., 2.5);
    p.line_to(21.5, 4.);
    p.quad_to(23.5, 6., 21.5, 8.);
    p.line_to(20., 9.5);
    p.close();
}

fn lyrics(p: &mut PathBuilder) {
    p.move_to(6., 2.);
    p.line_to(18., 2.);
    p.quad_to(23., 2., 23., 7.);
    p.line_to(23., 14.);
    p.quad_to(23., 19., 18., 19.);
    p.line_to(11., 19.);
    p.line_to(6., 22.5);
    p.quad_to(4., 24., 4., 21.5);
    p.line_to(4., 18.7);
    p.quad_to(1., 18., 1., 14.);
    p.line_to(1., 7.);
    p.quad_to(1., 2., 6., 2.);
    p.close();
    bar(p, 5., 6.5, 14., 2.7);
    bar(p, 5., 12., 10., 2.7);
}

fn mixer(p: &mut PathBuilder) {
    for (x, y) in [(4.5, 8.), (12., 16.), (19.5, 8.)] {
        bar(p, x - 1.5, 1., 3., y - 5.);
        block(p, x - 3.25, y - 2.5, 6.5, 5., 1.8);
        bar(p, x - 1.5, y + 4., 3., 19. - y);
    }
}

fn calendar(p: &mut PathBuilder) {
    p.move_to(2., 8.);
    p.quad_to(2., 4., 5.5, 4.);
    p.line_to(5.5, 2.5);
    p.cubic_to(5.5, 0., 9., 0., 9., 2.5);
    p.line_to(9., 4.);
    p.line_to(15., 4.);
    p.line_to(15., 2.5);
    p.cubic_to(15., 0., 18.5, 0., 18.5, 2.5);
    p.line_to(18.5, 4.);
    p.quad_to(22., 4., 22., 8.);
    p.line_to(22., 19.);
    p.quad_to(22., 23., 18., 23.);
    p.line_to(6., 23.);
    p.quad_to(2., 23., 2., 19.);
    p.close();
    bar(p, 4.5, 8., 15., 2.25);
    for x in [6.8, 12., 17.2] {
        p.push_circle(x, 14., 1.55);
    }
    for x in [6.8, 12.] {
        p.push_circle(x, 19., 1.55);
    }
}

fn microphone(p: &mut PathBuilder) {
    bar(p, 7.5, 1., 9., 13.);
    p.move_to(2.5, 10.);
    p.cubic_to(2.5, 7.5, 5.5, 7.5, 5.5, 10.);
    p.cubic_to(5.5, 18., 18.5, 18., 18.5, 10.);
    p.cubic_to(18.5, 7.5, 21.5, 7.5, 21.5, 10.);
    p.quad_to(21.5, 17.5, 14., 19.);
    p.line_to(14., 21.5);
    p.cubic_to(14., 24., 10., 24., 10., 21.5);
    p.line_to(10., 19.);
    p.quad_to(2.5, 17.5, 2.5, 10.);
    p.close();
}

fn headphones(p: &mut PathBuilder) {
    p.move_to(1., 13.);
    p.cubic_to(1., -2., 23., -2., 23., 13.);
    p.line_to(23., 17.);
    p.quad_to(23., 22., 18., 22.);
    p.quad_to(15., 22., 15., 19.);
    p.line_to(15., 14.);
    p.quad_to(15., 10.5, 19.5, 11.5);
    p.cubic_to(18.6, 3., 5.4, 3., 4.5, 11.5);
    p.quad_to(9., 10.5, 9., 14.);
    p.line_to(9., 19.);
    p.quad_to(9., 22., 6., 22.);
    p.quad_to(1., 22., 1., 17.);
    p.close();
}

fn bell(p: &mut PathBuilder) {
    p.move_to(10., 3.);
    p.cubic_to(10., 0., 14., 0., 14., 3.);
    p.quad_to(19.5, 4.5, 19.5, 11.);
    p.quad_to(19.5, 13., 21.5, 15.5);
    p.quad_to(23.5, 18.5, 19.5, 18.5);
    p.line_to(4.5, 18.5);
    p.quad_to(0.5, 18.5, 2.5, 15.5);
    p.quad_to(4.5, 13., 4.5, 11.);
    p.quad_to(4.5, 4.5, 10., 3.);
    p.close();
    p.move_to(8.5, 20.);
    p.cubic_to(8.5, 24.5, 15.5, 24.5, 15.5, 20.);
    p.close();
}

fn history(p: &mut PathBuilder) {
    p.move_to(4.3, 4.8);
    p.line_to(2.8, 3.3);
    p.quad_to(1., 1.5, 1., 4.);
    p.line_to(1., 10.);
    p.quad_to(1., 11., 2., 11.);
    p.line_to(8., 11.);
    p.quad_to(10.5, 11., 8.7, 9.2);
    p.line_to(6.8, 7.3);
    p.cubic_to(11., 2., 19.5, 5., 19.5, 12.);
    p.cubic_to(19.5, 20.5, 8., 22.5, 5., 15.);
    p.cubic_to(4., 12.5, 0.5, 14., 1.8, 16.5);
    p.cubic_to(6.5, 27., 23., 24., 23., 12.);
    p.cubic_to(23., 2., 11., -2.5, 4.3, 4.8);
    p.close();
    line(p, &[(12., 8.), (12., 12.), (15., 14.)], 3.);
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_skia::{FillRule, Paint, Pixmap};

    #[test]
    fn compact_symbols_have_visible_ink_within_their_slot() {
        for key in [
            "\u{e768}",
            "pause",
            "\u{e892}",
            "\u{e893}",
            "\u{eb51}",
            "\u{eb52}",
            "\u{e718}",
            "\u{e77a}",
            "\u{e713}",
            "\u{e74f}",
            "\u{e767}",
            "\u{e70e}",
            "\u{e70d}",
            "\u{e76b}",
            "\u{e76c}",
            "\u{e72b}",
            "\u{e72c}",
            "\u{e8d6}",
            "\u{e8b1}",
            "repeat",
            "repeat-one",
            "search",
            "\u{e77b}",
            "people",
            "\u{e93c}",
            "\u{e7f5}",
            "\u{e770}",
            "\u{ecaa}",
            "\u{e74d}",
            "\u{e70f}",
            "\u{e73e}",
            "\u{e710}",
            "lists",
            "lyrics",
            "queue",
            "mixer",
            "calendar",
            "journal",
            "bookmark",
            "timer",
            "karaoke",
            "headphones",
            "bell",
            "close",
            "volume",
            "history",
        ] {
            let mut slot = Pixmap::new(16, 16).unwrap();
            slot.fill_path(
                path(key).unwrap(),
                &Paint::default(),
                FillRule::EvenOdd,
                Transform::from_row(0.5, 0., 0., 0.5, 2., 2.),
                None,
            );
            let mut ink = 0;
            for (i, px) in slot.pixels().iter().enumerate() {
                if px.alpha() > 32 {
                    assert!(
                        (2..14).contains(&(i % 16)) && (2..14).contains(&(i / 16)),
                        "{key}"
                    );
                    ink += px.alpha() as u32;
                }
            }
            assert!(ink > 16 * 255, "{key}");
        }
    }
}
