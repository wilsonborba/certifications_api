//! Owned finite raster drawing. No HTML, SVG parsing, remote URLs or model styles.
//! Text uses the same bundled font as certificates and the already pinned shaping
//! implementation; only visible source values and labels enter this PNG.
use super::{VISUAL_HEIGHT, VISUAL_WIDTH, VisualCandidate, VisualKind, scalar_text};
use crate::core::{Error, Result};
use image::{Rgb, RgbImage};
use std::{collections::BTreeMap, io::Cursor};
use ttf_parser::{Face, GlyphId, OutlineBuilder};

const FONT: &[u8] =
    include_bytes!("../../presentation/assets/fonts/IBMPlexSansThai-Regular.ttf");
const SS: u32 = 2;
const INK: [u8; 3] = [36, 47, 61];
const BLUE: [u8; 3] = [57, 96, 125];
const GRID: [u8; 3] = [216, 223, 230];
fn invalid() -> Error {
    Error::unprocessable(
        "visual_layout_unavailable: Source labels cannot be drawn faithfully within finite bounds",
    )
}

pub(super) fn render(input: &VisualCandidate) -> Result<Vec<u8>> {
    let mut canvas = Canvas {
        image: RgbImage::from_pixel(VISUAL_WIDTH * SS, VISUAL_HEIGHT * SS, Rgb([255, 255, 255])),
    };
    match input.visual {
        VisualKind::Bar => bar(&mut canvas, input)?,
        VisualKind::Table => table(&mut canvas, input)?,
        VisualKind::Relations => relations(&mut canvas, input)?,
    }
    let image = image::imageops::resize(
        &canvas.image,
        VISUAL_WIDTH,
        VISUAL_HEIGHT,
        image::imageops::FilterType::Triangle,
    );
    let mut bytes = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .map_err(|_| Error::unavailable())?;
    Ok(bytes.into_inner())
}
struct Canvas {
    image: RgbImage,
}
impl Canvas {
    fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: [u8; 3]) {
        let (x0, y0) = (
            (x * SS as f32).floor().max(0.0) as u32,
            (y * SS as f32).floor().max(0.0) as u32,
        );
        let (x1, y1) = (
            ((x + w) * SS as f32).ceil().max(0.0) as u32,
            ((y + h) * SS as f32).ceil().max(0.0) as u32,
        );
        for yy in y0..y1.min(self.image.height()) {
            for xx in x0..x1.min(self.image.width()) {
                self.image.put_pixel(xx, yy, Rgb(color));
            }
        }
    }
    fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, color: [u8; 3]) {
        let steps = ((x1 - x0).abs().max((y1 - y0).abs()) * SS as f32).ceil() as u32;
        for index in 0..=steps {
            let t = if steps == 0 {
                0.0
            } else {
                index as f32 / steps as f32
            };
            self.rect(x0 + (x1 - x0) * t, y0 + (y1 - y0) * t, 0.8, 0.8, color);
        }
    }
    fn text(&mut self, text: &str, x: f32, y: f32, width: f32, nominal: f32) -> Result<()> {
        let face = rustybuzz::Face::from_slice(FONT, 0).ok_or_else(invalid)?;
        let units = face.units_per_em() as f32;
        let mut buffer = rustybuzz::UnicodeBuffer::new();
        buffer.push_str(text);
        buffer.guess_segment_properties();
        let glyphs = rustybuzz::shape(&face, &[], buffer);
        if glyphs.glyph_infos().iter().any(|info| info.glyph_id == 0) {
            return Err(invalid());
        }
        let advance: f32 = glyphs
            .glyph_positions()
            .iter()
            .map(|p| p.x_advance as f32)
            .sum();
        let size = nominal.min(width * units / advance.max(1.0));
        if size < 10.0 {
            return Err(invalid());
        }
        let scale = size * SS as f32 / units;
        let parsed = Face::parse(FONT, 0).map_err(|_| invalid())?;
        let mut cursor = x * SS as f32;
        for (info, pos) in glyphs.glyph_infos().iter().zip(glyphs.glyph_positions()) {
            let mut outline = Outline::default();
            if parsed
                .outline_glyph(GlyphId(info.glyph_id as u16), &mut outline)
                .is_some()
            {
                let dx = cursor + pos.x_offset as f32 * scale;
                let dy = y * SS as f32 - pos.y_offset as f32 * scale;
                self.fill(&outline, dx, dy, scale, INK);
            }
            cursor += pos.x_advance as f32 * scale;
        }
        Ok(())
    }
    fn fill(&mut self, outline: &Outline, dx: f32, dy: f32, scale: f32, color: [u8; 3]) {
        let contours: Vec<Vec<(f32, f32)>> = outline
            .contours
            .iter()
            .map(|c| {
                c.iter()
                    .map(|(x, y)| (dx + x * scale, dy - y * scale))
                    .collect()
            })
            .collect();
        let minimum = contours
            .iter()
            .flatten()
            .map(|p| p.1)
            .fold(f32::INFINITY, f32::min)
            .floor()
            .max(0.0) as u32;
        let maximum = contours
            .iter()
            .flatten()
            .map(|p| p.1)
            .fold(f32::NEG_INFINITY, f32::max)
            .ceil()
            .max(0.0) as u32;
        for y in minimum..maximum.min(self.image.height()) {
            let scan = y as f32 + 0.5;
            let mut crossings = Vec::new();
            for contour in &contours {
                if contour.len() < 2 {
                    continue;
                }
                for i in 0..contour.len() {
                    let (a, b) = (contour[i], contour[(i + 1) % contour.len()]);
                    if (a.1 <= scan && b.1 > scan) || (b.1 <= scan && a.1 > scan) {
                        crossings.push(a.0 + (scan - a.1) * (b.0 - a.0) / (b.1 - a.1));
                    }
                }
            }
            crossings.sort_by(f32::total_cmp);
            for pair in crossings.chunks_exact(2) {
                let left = pair[0].ceil().max(0.0) as u32;
                let right = pair[1].floor().max(0.0) as u32;
                for x in left..right.min(self.image.width()) {
                    self.image.put_pixel(x, y, Rgb(color));
                }
            }
        }
    }
}
#[derive(Default)]
struct Outline {
    contours: Vec<Vec<(f32, f32)>>,
    current: (f32, f32),
}
impl OutlineBuilder for Outline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.contours.push(vec![(x, y)]);
        self.current = (x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        if let Some(c) = self.contours.last_mut() {
            c.push((x, y));
        }
        self.current = (x, y);
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let (x0, y0) = self.current;
        for n in 1..=12 {
            let t = n as f32 / 12.0;
            let u = 1.0 - t;
            self.line_to(
                u * u * x0 + 2.0 * u * t * x1 + t * t * x,
                u * u * y0 + 2.0 * u * t * y1 + t * t * y,
            );
        }
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let (x0, y0) = self.current;
        for n in 1..=16 {
            let t = n as f32 / 16.0;
            let u = 1.0 - t;
            self.line_to(
                u * u * u * x0 + 3.0 * u * u * t * x1 + 3.0 * u * t * t * x2 + t * t * t * x,
                u * u * u * y0 + 3.0 * u * u * t * y1 + 3.0 * u * t * t * y2 + t * t * t * y,
            );
        }
    }
    fn close(&mut self) {}
}
fn field_label(field: &super::SourceField) -> String {
    let mut text = field.label.clone();
    if let Some(unit) = field.unit.as_ref().filter(|u| !u.is_empty()) {
        text.push_str(&format!(" ({unit})"));
    }
    text
}
fn table(canvas: &mut Canvas, input: &VisualCandidate) -> Result<()> {
    let columns = input.fields.len();
    let width = 944.0 / columns as f32;
    let height = 480.0 / (input.rows.len() + 1) as f32;
    for (column, field) in input.fields.iter().enumerate() {
        let x = 40.0 + column as f32 * width;
        canvas.rect(x, 50.0, width, height, [237, 241, 245]);
        canvas.text(
            &field_label(field),
            x + 10.0,
            50.0 + height * 0.65,
            width - 20.0,
            17.0,
        )?;
        for (index, row) in input.rows.iter().enumerate() {
            let y = 50.0 + (index + 1) as f32 * height;
            canvas.line(x, y, x + width, y, GRID);
            canvas.text(
                &scalar_text(&row[&field.name]),
                x + 10.0,
                y + height * 0.65,
                width - 20.0,
                17.0,
            )?;
        }
        canvas.line(x, 50.0, x, 530.0, GRID);
    }
    canvas.line(984.0, 50.0, 984.0, 530.0, GRID);
    canvas.line(40.0, 530.0, 984.0, 530.0, GRID);
    let notes: Vec<_> = input
        .fields
        .iter()
        .filter_map(|f| f.denominator_text.as_deref())
        .collect();
    if !notes.is_empty() {
        canvas.text(&notes.join("; "), 40.0, 575.0, 944.0, 14.0)?;
    }
    Ok(())
}
fn bar(canvas: &mut Canvas, input: &VisualCandidate) -> Result<()> {
    let category = input
        .mapping
        .get("category")
        .and_then(|v| v.first())
        .ok_or_else(invalid)?;
    let value = input
        .mapping
        .get("value")
        .and_then(|v| v.first())
        .ok_or_else(invalid)?;
    let field = input
        .fields
        .iter()
        .find(|f| f.name == *value)
        .ok_or_else(invalid)?;
    canvas.text(&field_label(field), 40.0, 40.0, 944.0, 22.0)?;
    let dimension = input
        .fields
        .iter()
        .find(|f| f.name == *category)
        .ok_or_else(invalid)?;
    canvas.text(&field_label(dimension), 40.0, 80.0, 270.0, 14.0)?;
    if let Some(denominator) = &field.denominator_text {
        canvas.text(denominator, 40.0, 64.0, 944.0, 14.0)?;
    }
    let maximum = input
        .rows
        .iter()
        .filter_map(|r| r[value].as_f64())
        .fold(0.0, f64::max)
        .max(1.0);
    let height = 480.0 / input.rows.len() as f32;
    for (index, row) in input.rows.iter().enumerate() {
        let y = 90.0 + index as f32 * height;
        canvas.text(
            &scalar_text(&row[category]),
            40.0,
            y + height * 0.65,
            270.0,
            18.0,
        )?;
        let number = row[value].as_f64().ok_or_else(invalid)?;
        let bar_width = (number / maximum * 520.0) as f32;
        canvas.rect(330.0, y + height * 0.17, bar_width, height * 0.66, BLUE);
        canvas.text(
            &scalar_text(&row[value]),
            865.0,
            y + height * 0.65,
            120.0,
            18.0,
        )?;
    }
    canvas.line(329.0, 90.0, 329.0, 570.0, GRID);
    Ok(())
}
fn relations(canvas: &mut Canvas, input: &VisualCandidate) -> Result<()> {
    let from = input
        .mapping
        .get("edge_source")
        .and_then(|v| v.first())
        .ok_or_else(invalid)?;
    let to = input
        .mapping
        .get("edge_target")
        .and_then(|v| v.first())
        .ok_or_else(invalid)?;
    let relation = input.mapping.get("label").and_then(|v| v.first());
    let levels = super::graph_levels(&input.rows, from, to).ok_or_else(invalid)?;
    let maximum = levels.values().copied().max().unwrap_or_default();
    let column = 944.0 / (maximum + 1) as f32;
    let box_width = (column - 36.0).min(176.0);
    let mut groups = BTreeMap::<usize, Vec<String>>::new();
    for (node, level) in &levels {
        groups.entry(*level).or_default().push(node.clone());
    }
    let mut positions = BTreeMap::new();
    for (level, nodes) in groups {
        for (index, node) in nodes.iter().enumerate() {
            positions.insert(
                node.clone(),
                (
                    40.0 + (level as f32 + 0.5) * column,
                    140.0 + (index as f32 + 0.5) * 400.0 / nodes.len() as f32,
                ),
            );
        }
    }
    let mut labels: Vec<(f32, f32, f32, f32)> = Vec::new();
    for row in &input.rows {
        let source = positions[&scalar_text(&row[from])];
        let target = positions[&scalar_text(&row[to])];
        let dx = target.0 - source.0;
        let dy = target.1 - source.1;
        let distance = (dx * dx + dy * dy).sqrt();
        let border =
            (box_width * 0.5 / dx.abs().max(0.01)).min(22.0 / dy.abs().max(0.01)) + 6.0 / distance;
        let start = (source.0 + dx * border, source.1 + dy * border);
        let end = (target.0 - dx * border, target.1 - dy * border);
        canvas.line(start.0, start.1, end.0, end.1, [116, 131, 144]);
        let angle = dy.atan2(dx);
        for side in [-0.45, 0.45] {
            canvas.line(
                end.0,
                end.1,
                end.0 - 10.0 * (angle + side).cos(),
                end.1 - 10.0 * (angle + side).sin(),
                [116, 131, 144],
            );
        }
        if let Some(label) = relation {
            let text = scalar_text(&row[label]);
            let width =
                110.0_f32.min(((end.0 - start.0).powi(2) + (end.1 - start.1).powi(2)).sqrt() - 8.0);
            if width < 25.0 {
                return Err(invalid());
            }
            let x = (start.0 + end.0) * 0.5 - width * 0.5;
            let y = (start.1 + end.1) * 0.5 - 12.0;
            let rect = (x, y - 16.0, width, 20.0);
            if labels.iter().any(|r| {
                rect.0 < r.0 + r.2
                    && rect.0 + rect.2 > r.0
                    && rect.1 < r.1 + r.3
                    && rect.1 + rect.3 > r.1
            }) {
                return Err(invalid());
            }
            labels.push(rect);
            canvas.rect(rect.0, rect.1, rect.2, rect.3, [255, 255, 255]);
            canvas.text(&text, x, y, width, 14.0)?;
        }
    }
    for (label, (x, y)) in positions {
        canvas.rect(
            x - box_width * 0.5,
            y - 22.0,
            box_width,
            44.0,
            [237, 241, 245],
        );
        canvas.text(
            &label,
            x - box_width * 0.5 + 10.0,
            y + 6.0,
            box_width - 20.0,
            16.0,
        )?;
    }
    Ok(())
}
