use std::fmt::Write as _;
use swf::{Color, FillStyle, Shape, ShapeRecord, Twips};

fn twips_to_px(t: Twips) -> f64 {
    f64::from(t.get()) / 20.0
}

fn color_to_svg(c: &Color) -> (String, f64) {
    let hex = format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b);
    let opacity = f64::from(c.a) / 255.0;
    (hex, opacity)
}

fn fill_style_to_svg(style: &FillStyle) -> (String, f64) {
    match style {
        FillStyle::Color(c) => color_to_svg(c),
        FillStyle::LinearGradient(g)
        | FillStyle::RadialGradient(g)
        | FillStyle::FocalGradient { gradient: g, .. } => g
            .records
            .first()
            .map_or_else(|| ("#888888".to_string(), 1.0), |r| color_to_svg(&r.color)),
        FillStyle::Bitmap { .. } => ("#cccccc".to_string(), 1.0),
    }
}

/// Convert a Flash `DefineShape` (v1..v4) into a standalone, valid SVG document.
pub fn shape_to_svg(shape: &Shape) -> String {
    let min_x = twips_to_px(shape.shape_bounds.x_min);
    let min_y = twips_to_px(shape.shape_bounds.y_min);
    let max_x = twips_to_px(shape.shape_bounds.x_max);
    let max_y = twips_to_px(shape.shape_bounds.y_max);
    let width = (max_x - min_x).max(1.0);
    let height = (max_y - min_y).max(1.0);

    let mut out = String::with_capacity(512);
    let _ = writeln!(
        out,
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="{min_x:.2} {min_y:.2} {width:.2} {height:.2}" width="{width:.2}" height="{height:.2}">"#
    );

    let mut fill_styles = shape.styles.fill_styles.clone();
    let mut line_styles = shape.styles.line_styles.clone();

    let mut cur_x: i32 = 0;
    let mut cur_y: i32 = 0;
    let mut cur_fill: Option<u32> = None;
    let mut cur_line: Option<u32> = None;
    let mut path_d = String::new();

    let flush_path = |out: &mut String,
                      path_d: &mut String,
                      fill_idx: Option<u32>,
                      line_idx: Option<u32>,
                      fills: &[FillStyle],
                      lines: &[swf::LineStyle]| {
        if path_d.is_empty() {
            return;
        }
        let (fill_attr, fill_opacity) = match fill_idx.and_then(|i| i.checked_sub(1)) {
            Some(idx) => fills
                .get(idx as usize)
                .map_or_else(|| ("none".to_string(), 1.0), fill_style_to_svg),
            None => ("none".to_string(), 1.0),
        };

        let (stroke_attr, stroke_width, stroke_opacity) =
            match line_idx.and_then(|i| i.checked_sub(1)) {
                Some(idx) => match lines.get(idx as usize) {
                    Some(ls) => {
                        let (c, op) = fill_style_to_svg(ls.fill_style());
                        (c, twips_to_px(ls.width()).max(0.5), op)
                    }
                    None => ("none".to_string(), 0.0, 1.0),
                },
                None => ("none".to_string(), 0.0, 1.0),
            };

        let _ = write!(out, r#"  <path d="{path_d}" fill="{fill_attr}""#);
        if fill_attr != "none" && (fill_opacity - 1.0).abs() > 0.001 {
            let _ = write!(out, r#" fill-opacity="{fill_opacity:.3}""#);
        }
        if stroke_attr != "none" {
            let _ = write!(
                out,
                r#" stroke="{stroke_attr}" stroke-width="{stroke_width:.2}" stroke-linecap="round" stroke-linejoin="round""#
            );
            if (stroke_opacity - 1.0).abs() > 0.001 {
                let _ = write!(out, r#" stroke-opacity="{stroke_opacity:.3}""#);
            }
        }
        out.push_str("/>\n");
        path_d.clear();
    };

    for record in &shape.shape {
        match record {
            ShapeRecord::StyleChange(sc) => {
                let style_changed = sc.fill_style_0.is_some()
                    || sc.fill_style_1.is_some()
                    || sc.line_style.is_some()
                    || sc.new_styles.is_some();

                if style_changed {
                    flush_path(
                        &mut out,
                        &mut path_d,
                        cur_fill,
                        cur_line,
                        &fill_styles,
                        &line_styles,
                    );
                }

                if let Some(new_styles) = &sc.new_styles {
                    fill_styles.clone_from(&new_styles.fill_styles);
                    line_styles.clone_from(&new_styles.line_styles);
                }
                if let Some(f0) = sc.fill_style_0 {
                    cur_fill = if f0 == 0 { None } else { Some(f0) };
                }
                if let Some(f1) = sc.fill_style_1
                    && f1 != 0
                {
                    cur_fill = Some(f1);
                }
                if let Some(ls) = sc.line_style {
                    cur_line = if ls == 0 { None } else { Some(ls) };
                }
                if let Some(mv) = sc.move_to {
                    cur_x = mv.x.get();
                    cur_y = mv.y.get();
                    let _ = write!(
                        path_d,
                        "M{:.2},{:.2} ",
                        f64::from(cur_x) / 20.0,
                        f64::from(cur_y) / 20.0
                    );
                }
            }
            ShapeRecord::StraightEdge { delta } => {
                if path_d.is_empty() {
                    let _ = write!(
                        path_d,
                        "M{:.2},{:.2} ",
                        f64::from(cur_x) / 20.0,
                        f64::from(cur_y) / 20.0
                    );
                }
                cur_x = cur_x.saturating_add(delta.dx.get());
                cur_y = cur_y.saturating_add(delta.dy.get());
                let _ = write!(
                    path_d,
                    "L{:.2},{:.2} ",
                    f64::from(cur_x) / 20.0,
                    f64::from(cur_y) / 20.0
                );
            }
            ShapeRecord::CurvedEdge {
                control_delta,
                anchor_delta,
            } => {
                if path_d.is_empty() {
                    let _ = write!(
                        path_d,
                        "M{:.2},{:.2} ",
                        f64::from(cur_x) / 20.0,
                        f64::from(cur_y) / 20.0
                    );
                }
                let cx = cur_x.saturating_add(control_delta.dx.get());
                let cy = cur_y.saturating_add(control_delta.dy.get());
                cur_x = cx.saturating_add(anchor_delta.dx.get());
                cur_y = cy.saturating_add(anchor_delta.dy.get());
                let _ = write!(
                    path_d,
                    "Q{:.2},{:.2} {:.2},{:.2} ",
                    f64::from(cx) / 20.0,
                    f64::from(cy) / 20.0,
                    f64::from(cur_x) / 20.0,
                    f64::from(cur_y) / 20.0
                );
            }
        }
    }

    flush_path(
        &mut out,
        &mut path_d,
        cur_fill,
        cur_line,
        &fill_styles,
        &line_styles,
    );
    out.push_str("</svg>\n");
    out
}
