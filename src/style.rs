use eframe::egui::*;

pub const INK: Color32 = Color32::from_rgb(245, 248, 255);
pub const DIM: Color32 = Color32::from_rgb(173, 184, 212);
pub const AQUA: Color32 = Color32::from_rgb(112, 239, 222);
pub const LILAC: Color32 = Color32::from_rgb(192, 171, 255);
pub const WARN: Color32 = Color32::from_rgb(255, 176, 154);
pub fn glass(alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(161, 180, 236, alpha)
}
fn font(strong: bool) -> FontFamily {
    if strong {
        FontFamily::Name("semibold".into())
    } else {
        FontFamily::Proportional
    }
}
pub fn setup(ctx: &Context) {
    let mut defs = FontDefinitions::default();
    let mut regular = defs.families[&FontFamily::Proportional].clone();
    if let Ok(bytes) = std::fs::read(r"C:\Windows\Fonts\segoeui.ttf") {
        defs.font_data
            .insert("segoe".into(), FontData::from_owned(bytes).into());
        regular.insert(0, "segoe".into());
    }
    defs.families.insert(font(false), regular.clone());
    if let Ok(bytes) = std::fs::read(r"C:\Windows\Fonts\seguisb.ttf") {
        defs.font_data
            .insert("semi".into(), FontData::from_owned(bytes).into());
        regular.insert(0, "semi".into());
    }
    defs.families.insert(font(true), regular);
    ctx.set_fonts(defs);
    ctx.style_mut(|s| {
        s.visuals = Visuals::dark();
        s.visuals.override_text_color = Some(INK);
        s.visuals.window_fill = Color32::from_rgb(26, 32, 55);
        s.visuals.extreme_bg_color = Color32::from_rgb(14, 18, 35);
        s.visuals.selection.bg_fill = Color32::from_rgb(48, 85, 109);
        s.visuals.widgets.inactive.bg_fill = glass(14);
        s.visuals.widgets.inactive.weak_bg_fill = glass(14);
        s.visuals.widgets.inactive.corner_radius = CornerRadius::same(9);
        s.visuals.widgets.hovered.corner_radius = CornerRadius::same(9);
        s.visuals.widgets.active.corner_radius = CornerRadius::same(9);
        s.visuals.widgets.hovered.weak_bg_fill = glass(32);
        s.visuals.widgets.hovered.bg_stroke = Stroke::new(1_f32, AQUA);
        s.spacing.item_spacing = vec2(9., 10.);
        s.spacing.button_padding = vec2(14., 8.);
        s.spacing.interact_size.y = 34.;
        s.text_styles
            .insert(TextStyle::Body, FontId::proportional(15.));
        s.text_styles
            .insert(TextStyle::Button, FontId::new(15., font(true)));
    });
}
pub fn text(s: impl Into<String>, size: f32, c: Color32) -> RichText {
    RichText::new(s)
        .font(FontId::new(size, font(true)))
        .color(c)
}
pub fn muted(s: impl Into<String>) -> RichText {
    RichText::new(s).color(DIM).size(14.)
}
pub fn panel() -> Frame {
    Frame::NONE
        .fill(Color32::from_rgba_unmultiplied(89, 107, 175, 33))
        .stroke(Stroke::new(1_f32, glass(32)))
        .inner_margin(20)
        .corner_radius(18)
}
pub fn primary(ui: &mut Ui, label: &str) -> bool {
    ui.add(
        Button::new(text(label, 15., Color32::from_rgb(9, 36, 45)))
            .fill(AQUA)
            .min_size(vec2(112., 40.))
            .corner_radius(11),
    )
    .clicked()
}
pub fn chip(ui: &mut Ui, label: &str, selected: bool) -> bool {
    ui.add(
        Button::new(text(label, 14., if selected { AQUA } else { DIM }))
            .fill(if selected {
                AQUA.gamma_multiply(0.13)
            } else {
                glass(9)
            })
            .stroke(Stroke::new(
                1_f32,
                if selected {
                    AQUA.gamma_multiply(0.5)
                } else {
                    glass(19)
                },
            ))
            .corner_radius(10),
    )
    .clicked()
}
pub fn backdrop(p: &Painter, rect: Rect) {
    let mut mesh = Mesh::default();
    let n = 32;
    for y in 0..=n {
        for x in 0..=n {
            let u = x as f32 / n as f32;
            let v = y as f32 / n as f32;
            let glow = |x: f32, y: f32, w: f32, h: f32| {
                (-(((u - x) / w).powi(2) + ((v - y) / h).powi(2))).exp()
            };
            let a = glow(0.73, 0.07, 0.32, 0.39);
            let b = glow(1.03, 0.42, 0.25, 0.38);
            let c = glow(0.02, 0.96, 0.35, 0.46);
            let rgb = Color32::from_rgb(
                (10. + 48. * a + 9. * b + 22. * c) as u8,
                (14. + 26. * a + 66. * b + 16. * c) as u8,
                (29. + 84. * a + 65. * b + 47. * c) as u8,
            );
            mesh.colored_vertex(rect.lerp_inside(vec2(u, v)), rgb);
            if y > 0 && x > 0 {
                let i = y * (n + 1) + x;
                mesh.add_triangle(i - n - 2, i - n - 1, i);
                mesh.add_triangle(i - n - 2, i, i - 1);
            }
        }
    }
    p.add(Shape::mesh(mesh));
}
pub fn play(p: &Painter, c: Pos2, r: f32, color: Color32) {
    let points = [(-0.25, -0.43), (0.46, 0.), (-0.25, 0.43)].map(|(x, y)| c + vec2(x * r, y * r));
    p.add(Shape::convex_polygon(points.to_vec(), color, Stroke::NONE));
}
pub fn orbit(p: &Painter, c: Pos2, r: f32) {
    for i in 0..42 {
        let t = i as f32 / 42.;
        let angle = -0.68 + t * 0.88;
        let points = (0..=112)
            .map(|k| {
                let v = k as f32 * std::f32::consts::TAU / 112.;
                let x = (1.34 + t * 0.40) * r * v.cos();
                let y = (0.40 + 0.4 * t) * r * v.sin();
                c + vec2(
                    x * angle.cos() - y * angle.sin(),
                    x * angle.sin() + y * angle.cos(),
                )
            })
            .collect::<Vec<_>>();
        let col = Color32::from_rgba_unmultiplied(
            (95. + 115. * t) as u8,
            (242. - 113. * t) as u8,
            255,
            75,
        );
        p.add(Shape::line(points, Stroke::new(0.85_f32, col)));
    }
    p.circle(
        c,
        r * 0.84,
        Color32::from_rgb(51, 58, 111),
        Stroke::new(1.5_f32, glass(135)),
    );
    for i in (1..=48).rev() {
        let f = i as f32 / 48.;
        p.circle_filled(
            c + vec2(-0.18, -0.20) * r * (1. - f),
            r * 0.81 * f,
            Color32::from_rgb((89. + 52. * f) as u8, (213. - 101. * f) as u8, 237),
        );
    }
    play(p, c, r * 1.08, INK);
    for (x, y) in [(-1.32, -0.67), (1.54, 0.42), (0.46, -1.05)] {
        let q = c + vec2(x * r, y * r);
        p.circle_filled(q, 6., glass(30));
        p.circle_filled(q, 2.4, INK);
    }
}
pub fn nav(ui: &mut Ui, i: usize, label: &str, on: bool) -> bool {
    let (rect, res) = ui.allocate_exact_size(vec2(ui.available_width(), 46.), Sense::click());
    if on || res.hovered() {
        ui.painter().rect(
            rect,
            12,
            if on {
                AQUA.gamma_multiply(0.12)
            } else {
                glass(12)
            },
            Stroke::new(
                1_f32,
                if on {
                    AQUA.gamma_multiply(0.26)
                } else {
                    glass(15)
                },
            ),
            StrokeKind::Inside,
        );
    }
    let color = if on { AQUA } else { DIM };
    let p = ui.painter();
    let c = pos2(rect.left() + 25., rect.center().y);
    let st = Stroke::new(1.7_f32, color);
    let line = |x: f32, y: f32, u: f32, v: f32| {
        p.line_segment([c + vec2(x, y), c + vec2(u, v)], st);
    };
    match i {
        0 => {
            p.circle_stroke(c, 9., st);
            line(0., -5., 0., 5.);
            line(-5., 0., 5., 0.);
        }
        1 => {
            for x in [-7., -2., 3.] {
                line(x, -8., x, 8.);
            }
            line(6., -8., 10., 8.);
        }
        2 => {
            for y in [-6., 0., 6.] {
                line(-3., y, 9., y);
                p.circle_filled(c + vec2(-8., y), 1.4, color);
            }
        }
        _ => {
            for (y, x) in [(-5., -3.), (5., 4.)] {
                line(-9., y, x - 3., y);
                line(x + 3., y, 9., y);
                p.circle_stroke(c + vec2(x, y), 2.6, st);
            }
        }
    }
    p.text(
        pos2(rect.left() + 47., c.y),
        Align2::LEFT_CENTER,
        label,
        FontId::new(16., font(true)),
        color,
    );
    res.clicked()
}
