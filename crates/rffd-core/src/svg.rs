use crate::{BitmapLibrary, RffdError};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    collections::{BTreeMap, HashMap},
    fmt::Write as _,
};
use swf::{
    Color, FillStyle, GradientInterpolation, GradientSpread, LineCapStyle, LineJoinStyle,
    LineStyle, Matrix, Shape, ShapeFlag, ShapeRecord, ShapeStyles,
};

const MAX_SVG_BYTES: usize = 128 << 20;
type Point = (i64, i64);

#[derive(Clone, Copy)]
struct Edge {
    start: Point,
    control: Option<Point>,
    end: Point,
}

impl Edge {
    fn reverse(self) -> Self {
        Self {
            start: self.end,
            end: self.start,
            ..self
        }
    }

    fn draw(self, path: &mut String) {
        let (x, y) = self.end;
        if let Some((cx, cy)) = self.control {
            let _ = write!(path, "Q{cx} {cy} {x} {y}");
        } else {
            let _ = write!(path, "L{x} {y}");
        }
    }
}

// Opposite sides of a shared edge run in opposite directions. Join each
// style's segments by endpoint, not by their order in the tag.
fn contours(edges: &[Edge]) -> String {
    let mut outgoing = HashMap::<Point, Vec<usize>>::new();
    for (i, edge) in edges.iter().enumerate().rev() {
        outgoing.entry(edge.start).or_default().push(i);
    }
    let mut used = vec![false; edges.len()];
    let mut path = String::new();
    for (i, first) in edges.iter().enumerate() {
        if used[i] {
            continue;
        }
        let (x, y) = first.start;
        let _ = write!(path, "M{x} {y}");
        let mut at = first.start;
        while let Some(group) = outgoing.get_mut(&at) {
            let Some(index) = group.pop() else { break };
            let edge = edges[index];
            used[index] = true;
            edge.draw(&mut path);
            at = edge.end;
            if at == first.start {
                break;
            }
        }
        path.push('Z');
    }
    path
}

fn transform(m: &Matrix) -> String {
    format!(
        "matrix({} {} {} {} {} {})",
        m.a.to_f64(),
        m.b.to_f64(),
        m.c.to_f64(),
        m.d.to_f64(),
        m.tx.get(),
        m.ty.get()
    )
}

fn color(c: Color) -> (String, f64) {
    (
        format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b),
        f64::from(c.a) / 255.,
    )
}

#[derive(Default)]
struct Drawing<'a> {
    library: Option<&'a BitmapLibrary<'a>>,
    images: HashMap<u16, (u32, u32)>,
    paints: usize,
    defs: String,
    paths: String,
    rule: &'static str,
}

impl Drawing<'_> {
    fn image(&mut self, id: u16) -> Result<Option<(u32, u32)>, RffdError> {
        if id == u16::MAX {
            return Ok(None);
        }
        let Some(library) = self.library else {
            return Ok(None);
        };
        if let Some(size) = self.images.get(&id) {
            return Ok(Some(*size));
        }
        let bitmap = library.get(id)?;
        let (w, h) = bitmap.dimensions()?;
        let mime = match bitmap.extension() {
            "jpg" => "jpeg",
            other => other,
        };
        if self.defs.len() + bitmap.data.len().div_ceil(3) * 4 > MAX_SVG_BYTES {
            return Err(RffdError::Limit("SVG bitmap data"));
        }
        let _ = write!(
            self.defs,
            r#"<image id="b{id}" width="{w}" height="{h}" xlink:href="data:image/{mime};base64,"#
        );
        STANDARD.encode_string(&bitmap.data, &mut self.defs);
        self.defs.push_str("\"/>\n");
        self.images.insert(id, (w, h));
        Ok(Some((w, h)))
    }

    fn paint(&mut self, style: &FillStyle) -> Result<(String, f64), RffdError> {
        let name = format!("p{}", self.paints);
        self.paints += 1;
        match style {
            FillStyle::Color(c) => return Ok(color(*c)),
            FillStyle::LinearGradient(g)
            | FillStyle::RadialGradient(g)
            | FillStyle::FocalGradient { gradient: g, .. } => {
                let spread = match g.spread {
                    GradientSpread::Pad => "pad",
                    GradientSpread::Reflect => "reflect",
                    GradientSpread::Repeat => "repeat",
                };
                let space = match g.interpolation {
                    GradientInterpolation::Rgb => "sRGB",
                    GradientInterpolation::LinearRgb => "linearRGB",
                };
                let tag = if matches!(style, FillStyle::LinearGradient(_)) {
                    "linearGradient"
                } else {
                    "radialGradient"
                };
                let _ = write!(
                    self.defs,
                    r#"<{tag} id="{name}" gradientUnits="userSpaceOnUse" gradientTransform="{}" spreadMethod="{spread}" color-interpolation="{space}" "#,
                    transform(&g.matrix)
                );
                match style {
                    FillStyle::LinearGradient(_) => self
                        .defs
                        .push_str(r#"x1="-16384" x2="16384" y1="0" y2="0">"#),
                    _ => {
                        let fx = if let FillStyle::FocalGradient { focal_point, .. } = style {
                            focal_point.to_f64().clamp(-1., 1.) * 16384.
                        } else {
                            0.
                        };
                        let _ = write!(self.defs, r#"cx="0" cy="0" r="16384" fx="{fx}" fy="0">"#);
                    }
                }
                for stop in &g.records {
                    let (rgb, alpha) = color(stop.color);
                    let offset = f64::from(stop.ratio) / 255.;
                    let _ = write!(
                        self.defs,
                        r#"<stop offset="{offset:.6}" stop-color="{rgb}" stop-opacity="{alpha:.6}"/>"#
                    );
                }
                let _ = writeln!(self.defs, "</{tag}>");
            }
            FillStyle::Bitmap {
                id,
                matrix,
                is_smoothed,
                ..
            } => {
                let Some((w, h)) = self.image(*id)? else {
                    return Ok(("none".into(), 1.));
                };
                let rendering = if *is_smoothed { "auto" } else { "pixelated" };
                let _ = writeln!(
                    self.defs,
                    r##"<pattern id="{name}" patternUnits="userSpaceOnUse" width="{w}" height="{h}" patternTransform="{}"><use xlink:href="#b{id}" image-rendering="{rendering}"/></pattern>"##,
                    transform(matrix)
                );
            }
        }
        Ok((format!("url(#{name})"), 1.))
    }

    fn fill(&mut self, style: &FillStyle, edges: &[Edge]) -> Result<(), RffdError> {
        let d = contours(edges);
        if let FillStyle::Bitmap {
            id,
            matrix,
            is_smoothed,
            is_repeating: false,
        } = style
        {
            if self.image(*id)?.is_some() {
                let clip = self.paints;
                self.paints += 1;
                let _ = writeln!(
                    self.defs,
                    r#"<clipPath id="c{clip}"><path d="{d}" clip-rule="{}"/></clipPath>"#,
                    self.rule
                );
                let rendering = if *is_smoothed { "auto" } else { "pixelated" };
                let _ = writeln!(
                    self.paths,
                    r##"<g clip-path="url(#c{clip})"><use xlink:href="#b{id}" image-rendering="{rendering}" transform="{}"/></g>"##,
                    transform(matrix)
                );
            }
        } else {
            let (paint, alpha) = self.paint(style)?;
            let _ = writeln!(
                self.paths,
                r#"<path d="{d}" fill="{paint}" fill-opacity="{alpha:.6}" fill-rule="{}"/>"#,
                self.rule
            );
        }
        Ok(())
    }

    fn stroke(&mut self, style: &LineStyle, d: &str) -> Result<(), RffdError> {
        let (paint, alpha) = self.paint(style.fill_style())?;
        let width = if style.width().get() == 0 {
            20
        } else {
            style.width().get()
        };
        let cap = match style.start_cap() {
            LineCapStyle::None => "butt",
            LineCapStyle::Round => "round",
            LineCapStyle::Square => "square",
        };
        let (join, miter) = match style.join_style() {
            LineJoinStyle::Round => ("round", 4.),
            LineJoinStyle::Bevel => ("bevel", 4.),
            LineJoinStyle::Miter(limit) => ("miter", limit.to_f64().max(1.)),
        };
        let _ = writeln!(
            self.paths,
            r#"<path d="{d}" fill="none" stroke="{paint}" stroke-width="{width}" stroke-opacity="{alpha:.6}" stroke-linecap="{cap}" stroke-linejoin="{join}" stroke-miterlimit="{miter}"/>"#
        );
        Ok(())
    }

    fn check_len(&self) -> Result<(), RffdError> {
        if self.paths.len() + self.defs.len() > MAX_SVG_BYTES {
            Err(RffdError::Limit("SVG output"))
        } else {
            Ok(())
        }
    }
}

#[derive(Default)]
struct Layer {
    fills: BTreeMap<u32, Vec<Edge>>,
    lines: Vec<(u32, String, Point)>,
}

impl Layer {
    fn render(&mut self, drawing: &mut Drawing<'_>, styles: &ShapeStyles) -> Result<(), RffdError> {
        for (i, edges) in std::mem::take(&mut self.fills) {
            if let Some(style) = styles.fill_styles.get(i as usize - 1) {
                drawing.fill(style, &edges)?;
                drawing.check_len()?;
            }
        }
        for (i, path, _) in self.lines.drain(..) {
            if let Some(style) = styles.line_styles.get(i as usize - 1) {
                drawing.stroke(style, &path)?;
                drawing.check_len()?;
            }
        }
        Ok(())
    }
}

/// Export a shape without its movie dictionary. Use `shape_to_svg_with_bitmaps`
/// when the shape references other characters.
pub fn shape_to_svg(shape: &Shape) -> String {
    draw(shape, None).unwrap_or_else(|_| "<svg xmlns=\"http://www.w3.org/2000/svg\"/>\n".into())
}

pub fn shape_to_svg_with_bitmaps(
    shape: &Shape,
    library: &BitmapLibrary<'_>,
) -> Result<String, RffdError> {
    draw(shape, Some(library))
}

fn draw(shape: &Shape, library: Option<&BitmapLibrary<'_>>) -> Result<String, RffdError> {
    if shape.shape.len() > 1_000_000 {
        return Err(RffdError::Limit("SVG record count"));
    }
    let rule = if shape.flags.contains(ShapeFlag::NON_ZERO_WINDING_RULE) {
        "nonzero"
    } else {
        "evenodd"
    };
    let mut drawing = Drawing {
        library,
        rule,
        ..Default::default()
    };
    let mut styles = &shape.styles;
    let mut layer = Layer::default();
    let mut pen = (0i64, 0i64);
    let (mut left, mut right, mut line) = (0, 0, 0);
    let mut new_stroke = true;
    for record in &shape.shape {
        let start = pen;
        let control = match record {
            ShapeRecord::StyleChange(change) => {
                if let Some(next) = &change.new_styles {
                    layer.render(&mut drawing, styles)?;
                    styles = next;
                    new_stroke = true;
                }
                if let Some(pos) = change.move_to {
                    pen = (i64::from(pos.x.get()), i64::from(pos.y.get()));
                    new_stroke = true;
                }
                left = change.fill_style_0.unwrap_or(left);
                right = change.fill_style_1.unwrap_or(right);
                if let Some(id) = change.line_style {
                    new_stroke |= line != id;
                    line = id;
                }
                continue;
            }
            ShapeRecord::StraightEdge { delta } => {
                pen.0 += i64::from(delta.dx.get());
                pen.1 += i64::from(delta.dy.get());
                None
            }
            ShapeRecord::CurvedEdge {
                control_delta,
                anchor_delta,
            } => {
                let mid = (
                    pen.0 + i64::from(control_delta.dx.get()),
                    pen.1 + i64::from(control_delta.dy.get()),
                );
                pen = (
                    mid.0 + i64::from(anchor_delta.dx.get()),
                    mid.1 + i64::from(anchor_delta.dy.get()),
                );
                Some(mid)
            }
        };
        let edge = Edge {
            start,
            end: pen,
            control,
        };
        if left != right {
            if left != 0 {
                layer.fills.entry(left).or_default().push(edge.reverse());
            }
            if right != 0 {
                layer.fills.entry(right).or_default().push(edge);
            }
        }
        if line != 0 {
            if new_stroke {
                layer
                    .lines
                    .push((line, format!("M{} {}", start.0, start.1), start));
                new_stroke = false;
            }
            if let Some((_, path, origin)) = layer.lines.last_mut() {
                edge.draw(path);
                if pen == *origin
                    && styles
                        .line_styles
                        .get(line as usize - 1)
                        .is_some_and(LineStyle::allow_close)
                {
                    path.push('Z');
                    new_stroke = true;
                }
            }
        }
    }
    layer.render(&mut drawing, styles)?;
    let bounds = &shape.shape_bounds;
    let (x, y) = (bounds.x_min.get(), bounds.y_min.get());
    let w = (i64::from(bounds.x_max.get()) - i64::from(x)).max(1);
    let h = (i64::from(bounds.y_max.get()) - i64::from(y)).max(1);
    Ok(format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" viewBox=\"{x} {y} {w} {h}\" width=\"{}\" height=\"{}\">\n<defs>{}</defs>\n{}</svg>\n",
        w as f64 / 20.,
        h as f64 / 20.,
        drawing.defs,
        drawing.paths
    ))
}
