//! 可编辑标注会话的序列化与坐标归一化（纯逻辑，平台无关）。
//!
//! 文件格式（UTF-8 文本，按行存储）：
//!
//! ```text
//! PureShotSession\t1
//! meta\tnext_step=<u32>
//! <kind>\t<key>=<value>\t<key>=<value>...
//! ```
//!
//! - 首行固定为 [`SESSION_HEADER`]；缺失或版本不匹配时解码返回空结果（`skipped_unknown = 0`）。
//! - `meta` 行总是写出；`next_step` 缺失或值非法时按 `0` 处理。
//! - 字符串值使用带双引号的 TOML 基本字符串转义（反斜杠、引号、换行、回车、制表符、
//!   退格、换页与其他控制字符），确保不会破坏按制表符与换行分列分行的结构。
//! - 浮点字段使用 Rust `Debug` 最短可往返格式，解析结果与原始值 `==`。
//! - 已知 kind 只要求核心几何字段存在（见各 `decode_*` 函数）；其余字段缺失时回退默认值，
//!   出现无法解析的字段值或缺少核心字段时跳过整行并计入 `skipped_unknown`。
//! - 未知 kind 行跳过并计入 `skipped_unknown`；已知 kind 中的未知字段键忽略，
//!   以便后续版本追加新字段。
//!
//! 本模块不读取系统时间、不访问文件或平台 API。

use std::fmt::Write as _;

use pureshot_core::{PhysicalPoint, PhysicalRect, Rgba};

use super::{Annotation, ArrowStyle, LineStyle, MosaicEffect, ShapeKind, StepFormat, StrokeMode};
use crate::config;

pub const SESSION_HEADER: &str = "PureShotSession\t1";

/// 缺少 `color` 等主颜色字段时的默认色（与默认标注色一致）。
const DEFAULT_COLOR: Rgba = Rgba::new(0xD9, 0x4B, 0x38, 0xFF);
/// 缺少 `box_color` 时的默认标签底色（纯黑不透明）。
const DEFAULT_BOX_COLOR: Rgba = Rgba::new(0x00, 0x00, 0x00, 0xFF);

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DecodedAnnotations {
    pub annotations: Vec<Annotation>,
    pub next_step: u32,
    /// 未知 kind 与无法解析的标注行数量
    pub skipped_unknown: usize,
}

/// 首行 `PureShotSession\t1`；其后一行 `meta\tnext_step=<u32>`（总是写出）；
/// 每个标注一行 `kind\tkey=value\tkey=value...`。
pub fn encode_annotations(annotations: &[Annotation], next_step: u32) -> String {
    let mut out = String::new();
    out.push_str(SESSION_HEADER);
    out.push('\n');
    let _ = writeln!(out, "meta\tnext_step={next_step}");
    for annotation in annotations {
        out.push_str(&encode_annotation(annotation));
        out.push('\n');
    }
    out
}

pub fn decode_annotations(src: &str) -> DecodedAnnotations {
    let mut lines = src.lines();
    let Some(header) = lines.next() else {
        return DecodedAnnotations::default();
    };
    if header != SESSION_HEADER {
        return DecodedAnnotations::default();
    }

    let mut decoded = DecodedAnnotations::default();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let mut tokens = line.split('\t');
        let kind = tokens.next().unwrap_or("");
        if kind == "meta" {
            decode_meta(tokens, &mut decoded);
            continue;
        }
        let fields = match collect_fields(tokens) {
            Ok(fields) => fields,
            Err(()) => {
                decoded.skipped_unknown += 1;
                continue;
            }
        };
        match decode_annotation(kind, &fields) {
            Ok(Some(annotation)) => decoded.annotations.push(annotation),
            Ok(None) | Err(()) => decoded.skipped_unknown += 1,
        }
    }
    decoded
}

/// 平移标注坐标（历史会话归一化到原始帧本地坐标）：Shape/Spotlight rect、
/// Arrow start/end/control、Polyline points+controls、Pen points、Text pos、
/// Label dot、Step center、Mosaic rect+points 的 x/y 各加 dx/dy；
/// Watermark 的 offset_x/offset_y 是相对帧原点偏移，不平移。
pub fn offset_annotations(annotations: &mut [Annotation], dx: i32, dy: i32) {
    if dx == 0 && dy == 0 {
        return;
    }
    for annotation in annotations {
        match annotation {
            Annotation::Shape { rect, .. } => *rect = rect.translated(dx, dy),
            Annotation::Spotlight { rect, .. } => *rect = rect.translated(dx, dy),
            Annotation::Arrow {
                start,
                end,
                control,
                ..
            } => {
                shift_point(start, dx, dy);
                shift_point(end, dx, dy);
                if let Some(control) = control {
                    shift_point(control, dx, dy);
                }
            }
            Annotation::Polyline {
                points, controls, ..
            } => {
                for point in points {
                    shift_point(point, dx, dy);
                }
                for control in controls.iter_mut().flatten() {
                    shift_point(control, dx, dy);
                }
            }
            Annotation::Pen { points, .. } => {
                for point in points {
                    shift_point(point, dx, dy);
                }
            }
            Annotation::Text { pos, .. } => shift_point(pos, dx, dy),
            Annotation::Label { dot, .. } => shift_point(dot, dx, dy),
            Annotation::Step { center, .. } => shift_point(center, dx, dy),
            Annotation::Mosaic { rect, points, .. } | Annotation::Restore { rect, points, .. } => {
                *rect = rect.translated(dx, dy);
                for point in points {
                    shift_point(point, dx, dy);
                }
            }
            Annotation::Watermark { .. } => {}
        }
    }
}

fn shift_point(point: &mut PhysicalPoint, dx: i32, dy: i32) {
    point.x += dx;
    point.y += dy;
}

fn decode_meta<'a>(tokens: impl Iterator<Item = &'a str>, decoded: &mut DecodedAnnotations) {
    for token in tokens {
        if token.is_empty() {
            continue;
        }
        let Some((key, value)) = token.split_once('=') else {
            continue;
        };
        if key == "next_step" {
            decoded.next_step = value.parse::<u32>().unwrap_or(0);
        }
    }
}

fn collect_fields<'a>(
    tokens: impl Iterator<Item = &'a str>,
) -> Result<Vec<(&'a str, &'a str)>, ()> {
    let mut fields = Vec::new();
    for token in tokens {
        if token.is_empty() {
            continue;
        }
        let (key, value) = token.split_once('=').ok_or(())?;
        if key.is_empty() {
            return Err(());
        }
        fields.push((key, value));
    }
    Ok(fields)
}

fn field<'a>(fields: &[(&'a str, &'a str)], key: &str) -> Option<&'a str> {
    fields
        .iter()
        .rev()
        .find_map(|&(field_key, value)| (field_key == key).then_some(value))
}

fn required<'a>(fields: &[(&'a str, &'a str)], key: &str) -> Result<&'a str, ()> {
    field(fields, key).ok_or(())
}

fn optional<'a, T>(
    fields: &[(&'a str, &'a str)],
    key: &str,
    default: T,
    parse: impl FnOnce(&str) -> Result<T, ()>,
) -> Result<T, ()> {
    match field(fields, key) {
        Some(value) => parse(value),
        None => Ok(default),
    }
}

fn encode_annotation(annotation: &Annotation) -> String {
    let mut out = String::new();
    match annotation {
        Annotation::Shape {
            kind,
            rect,
            color,
            thickness,
            line_style,
            filled,
            corner_radius,
        } => {
            let _ = write!(
                out,
                "shape\tkind={}\trect={}\tcolor={}\tthickness={:?}\tline_style={}\tfilled={}\tcorner_radius={:?}",
                config::shape_kind_key(*kind),
                encode_rect(*rect),
                encode_rgba(*color),
                *thickness,
                config::line_style_key(*line_style),
                *filled,
                *corner_radius,
            );
        }
        Annotation::Spotlight {
            kind,
            rect,
            corner_radius,
            opacity,
        } => {
            let _ = write!(
                out,
                "spotlight\tkind={}\trect={}\tcorner_radius={:?}\topacity={}",
                config::shape_kind_key(*kind),
                encode_rect(*rect),
                *corner_radius,
                *opacity,
            );
        }
        Annotation::Arrow {
            start,
            end,
            control,
            color,
            thickness,
            style,
        } => {
            let _ = write!(
                out,
                "arrow\tstart={}\tend={}\tcontrol={}\tcolor={}\tthickness={:?}\tstyle={}",
                encode_point(*start),
                encode_point(*end),
                encode_optional_point(*control),
                encode_rgba(*color),
                *thickness,
                config::arrow_style_key(*style),
            );
        }
        Annotation::Polyline {
            points,
            controls,
            color,
            thickness,
            line_style,
        } => {
            let _ = write!(
                out,
                "polyline\tpoints={}\tcontrols={}\tcolor={}\tthickness={:?}\tline_style={}",
                encode_points(points),
                encode_controls(controls),
                encode_rgba(*color),
                *thickness,
                config::line_style_key(*line_style),
            );
        }
        Annotation::Pen {
            points,
            color,
            thickness,
            line_style,
        } => {
            let _ = write!(
                out,
                "pen\tpoints={}\tcolor={}\tthickness={:?}\tline_style={}",
                encode_points(points),
                encode_rgba(*color),
                *thickness,
                config::line_style_key(*line_style),
            );
        }
        Annotation::Text {
            pos,
            text,
            color,
            font_size,
            bold,
            italic,
            outline,
            background,
            underline,
        } => {
            let _ = write!(
                out,
                "text\tpos={}\ttext={}\tcolor={}\tfont_size={}\tbold={}\titalic={}\toutline={}\tbackground={}\tunderline={}",
                encode_point(*pos),
                encode_string(text),
                encode_rgba(*color),
                *font_size,
                *bold,
                *italic,
                *outline,
                encode_optional_rgba(*background),
                *underline,
            );
        }
        Annotation::Label {
            dot,
            text,
            color,
            box_color,
            font_px,
        } => {
            let _ = write!(
                out,
                "label\tdot={}\ttext={}\tcolor={}\tbox_color={}\tfont_px={}",
                encode_point(*dot),
                encode_string(text),
                encode_rgba(*color),
                encode_rgba(*box_color),
                *font_px,
            );
        }
        Annotation::Step {
            center,
            number,
            format,
            color,
            size,
        } => {
            let _ = write!(
                out,
                "step\tcenter={}\tnumber={}\tformat={}\tcolor={}\tsize={}",
                encode_point(*center),
                *number,
                config::step_format_key(*format),
                encode_rgba(*color),
                *size,
            );
        }
        Annotation::Mosaic {
            mode,
            rect,
            points,
            brush_radius,
            effect,
            strength,
        } => {
            let _ = write!(
                out,
                "mosaic\tmode={}\trect={}\tpoints={}\tbrush_radius={:?}\teffect={}\tstrength={}",
                config::stroke_mode_key(*mode),
                encode_rect(*rect),
                encode_points(points),
                *brush_radius,
                config::mosaic_effect_key(*effect),
                *strength,
            );
        }
        Annotation::Restore {
            mode,
            rect,
            points,
            brush_radius,
        } => {
            let _ = write!(
                out,
                "restore\tmode={}\trect={}\tpoints={}\tbrush_radius={:?}",
                config::stroke_mode_key(*mode),
                encode_rect(*rect),
                encode_points(points),
                *brush_radius,
            );
        }
        Annotation::Watermark {
            text,
            color,
            font_size,
            opacity,
            angle_deg,
            spacing,
            offset_x,
            offset_y,
        } => {
            let _ = write!(
                out,
                "watermark\ttext={}\tcolor={}\tfont_size={}\topacity={}\tangle_deg={}\tspacing={}\toffset_x={}\toffset_y={}",
                encode_string(text),
                encode_rgba(*color),
                *font_size,
                *opacity,
                *angle_deg,
                *spacing,
                *offset_x,
                *offset_y,
            );
        }
    }
    out
}

fn decode_annotation(kind: &str, fields: &[(&str, &str)]) -> Result<Option<Annotation>, ()> {
    let annotation = match kind {
        "shape" => decode_shape(fields)?,
        "spotlight" => decode_spotlight(fields)?,
        "arrow" => decode_arrow(fields)?,
        "polyline" => decode_polyline(fields)?,
        "pen" => decode_pen(fields)?,
        "text" => decode_text(fields)?,
        "label" => decode_label(fields)?,
        "step" => decode_step(fields)?,
        "mosaic" => decode_mosaic(fields)?,
        "restore" => decode_restore(fields)?,
        "watermark" => decode_watermark(fields)?,
        _ => return Ok(None),
    };
    Ok(Some(annotation))
}

fn decode_shape(fields: &[(&str, &str)]) -> Result<Annotation, ()> {
    let rect = parse_rect(required(fields, "rect")?)?;
    let kind = optional(fields, "kind", ShapeKind::Rect, parse_shape_kind)?;
    let color = optional(fields, "color", DEFAULT_COLOR, parse_rgba)?;
    let thickness = optional(fields, "thickness", 0.0, parse_f32)?;
    let line_style = optional(fields, "line_style", LineStyle::Solid, parse_line_style)?;
    let filled = optional(fields, "filled", false, parse_bool)?;
    let corner_radius = optional(fields, "corner_radius", 0.0, parse_f32)?;
    Ok(Annotation::Shape {
        kind,
        rect,
        color,
        thickness,
        line_style,
        filled,
        corner_radius,
    })
}

fn decode_spotlight(fields: &[(&str, &str)]) -> Result<Annotation, ()> {
    let rect = parse_rect(required(fields, "rect")?)?;
    let kind = optional(fields, "kind", ShapeKind::Rect, parse_shape_kind)?;
    let corner_radius = optional(fields, "corner_radius", 0.0, parse_f32)?;
    let opacity = optional(fields, "opacity", 0, parse_u8)?;
    Ok(Annotation::Spotlight {
        kind,
        rect,
        corner_radius,
        opacity,
    })
}

fn decode_arrow(fields: &[(&str, &str)]) -> Result<Annotation, ()> {
    let start = parse_point(required(fields, "start")?)?;
    let end = parse_point(required(fields, "end")?)?;
    let control = optional(fields, "control", None, parse_optional_point)?;
    let color = optional(fields, "color", DEFAULT_COLOR, parse_rgba)?;
    let thickness = optional(fields, "thickness", 0.0, parse_f32)?;
    let style = optional(fields, "style", ArrowStyle::OpenSingle, parse_arrow_style)?;
    Ok(Annotation::Arrow {
        start,
        end,
        control,
        color,
        thickness,
        style,
    })
}

fn decode_polyline(fields: &[(&str, &str)]) -> Result<Annotation, ()> {
    let points = parse_points(required(fields, "points")?)?;
    let controls = optional(fields, "controls", Vec::new(), parse_controls)?;
    let color = optional(fields, "color", DEFAULT_COLOR, parse_rgba)?;
    let thickness = optional(fields, "thickness", 0.0, parse_f32)?;
    let line_style = optional(fields, "line_style", LineStyle::Solid, parse_line_style)?;
    Ok(Annotation::Polyline {
        points,
        controls,
        color,
        thickness,
        line_style,
    })
}

fn decode_pen(fields: &[(&str, &str)]) -> Result<Annotation, ()> {
    let points = parse_points(required(fields, "points")?)?;
    let color = optional(fields, "color", DEFAULT_COLOR, parse_rgba)?;
    let thickness = optional(fields, "thickness", 0.0, parse_f32)?;
    let line_style = optional(fields, "line_style", LineStyle::Solid, parse_line_style)?;
    Ok(Annotation::Pen {
        points,
        color,
        thickness,
        line_style,
    })
}

fn decode_text(fields: &[(&str, &str)]) -> Result<Annotation, ()> {
    let pos = parse_point(required(fields, "pos")?)?;
    let text = optional(fields, "text", String::new(), parse_string)?;
    let color = optional(fields, "color", DEFAULT_COLOR, parse_rgba)?;
    let font_size = optional(fields, "font_size", 0, parse_u32)?;
    let bold = optional(fields, "bold", false, parse_bool)?;
    let italic = optional(fields, "italic", false, parse_bool)?;
    let outline = optional(fields, "outline", false, parse_bool)?;
    let background = optional(fields, "background", None, parse_optional_rgba)?;
    let underline = optional(fields, "underline", false, parse_bool)?;
    Ok(Annotation::Text {
        pos,
        text,
        color,
        font_size,
        bold,
        italic,
        outline,
        background,
        underline,
    })
}

fn decode_label(fields: &[(&str, &str)]) -> Result<Annotation, ()> {
    let dot = parse_point(required(fields, "dot")?)?;
    let text = optional(fields, "text", String::new(), parse_string)?;
    let color = optional(fields, "color", DEFAULT_COLOR, parse_rgba)?;
    let box_color = optional(fields, "box_color", DEFAULT_BOX_COLOR, parse_rgba)?;
    let font_px = optional(fields, "font_px", 0, parse_u32)?;
    Ok(Annotation::Label {
        dot,
        text,
        color,
        box_color,
        font_px,
    })
}

fn decode_step(fields: &[(&str, &str)]) -> Result<Annotation, ()> {
    let center = parse_point(required(fields, "center")?)?;
    let number = optional(fields, "number", 0, parse_u32)?;
    let format = optional(fields, "format", StepFormat::Arabic, parse_step_format)?;
    let color = optional(fields, "color", DEFAULT_COLOR, parse_rgba)?;
    let size = optional(fields, "size", 0, parse_u32)?;
    Ok(Annotation::Step {
        center,
        number,
        format,
        color,
        size,
    })
}

fn decode_mosaic(fields: &[(&str, &str)]) -> Result<Annotation, ()> {
    let rect = parse_rect(required(fields, "rect")?)?;
    let mode = optional(fields, "mode", StrokeMode::Rect, parse_stroke_mode)?;
    let points = optional(fields, "points", Vec::new(), parse_points)?;
    let brush_radius = optional(fields, "brush_radius", 0.0, parse_f32)?;
    let effect = optional(
        fields,
        "effect",
        MosaicEffect::Pixelate,
        parse_mosaic_effect,
    )?;
    let strength = optional(fields, "strength", 0, parse_u32)?;
    Ok(Annotation::Mosaic {
        mode,
        rect,
        points,
        brush_radius,
        effect,
        strength,
    })
}

fn decode_restore(fields: &[(&str, &str)]) -> Result<Annotation, ()> {
    let rect = parse_rect(required(fields, "rect")?)?;
    let mode = optional(fields, "mode", StrokeMode::Rect, parse_stroke_mode)?;
    let points = optional(fields, "points", Vec::new(), parse_points)?;
    let brush_radius = optional(fields, "brush_radius", 0.0, parse_f32)?;
    Ok(Annotation::Restore {
        mode,
        rect,
        points,
        brush_radius,
    })
}

fn decode_watermark(fields: &[(&str, &str)]) -> Result<Annotation, ()> {
    let text = optional(fields, "text", String::new(), parse_string)?;
    let color = optional(fields, "color", DEFAULT_COLOR, parse_rgba)?;
    let font_size = optional(fields, "font_size", 0, parse_u32)?;
    let opacity = optional(fields, "opacity", 0, parse_u8)?;
    let angle_deg = optional(fields, "angle_deg", 0, parse_i32)?;
    let spacing = optional(fields, "spacing", 0, parse_u32)?;
    let offset_x = optional(fields, "offset_x", 0, parse_i32)?;
    let offset_y = optional(fields, "offset_y", 0, parse_i32)?;
    Ok(Annotation::Watermark {
        text,
        color,
        font_size,
        opacity,
        angle_deg,
        spacing,
        offset_x,
        offset_y,
    })
}

fn encode_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            ch if ch.is_control() => {
                let _ = write!(out, "\\u{:04X}", ch as u32);
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn parse_string(raw: &str) -> Result<String, ()> {
    let inner = raw
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .ok_or(())?;
    let mut chars = inner.chars();
    let mut out = String::with_capacity(inner.len());
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next().ok_or(())? {
            '\\' => out.push('\\'),
            '"' => out.push('"'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'b' => out.push('\u{08}'),
            'f' => out.push('\u{0C}'),
            'u' => out.push(parse_unicode_escape(&mut chars, 4)?),
            'U' => out.push(parse_unicode_escape(&mut chars, 8)?),
            _ => return Err(()),
        }
    }
    Ok(out)
}

fn parse_unicode_escape(chars: &mut std::str::Chars<'_>, digits: usize) -> Result<char, ()> {
    let mut code = 0u32;
    for _ in 0..digits {
        let ch = chars.next().ok_or(())?;
        let digit = ch.to_digit(16).ok_or(())?;
        code = code
            .checked_mul(16)
            .and_then(|value| value.checked_add(digit))
            .ok_or(())?;
    }
    char::from_u32(code).ok_or(())
}

fn encode_rgba(color: Rgba) -> String {
    format!(
        "#{:02X}{:02X}{:02X}{:02X}",
        color.r, color.g, color.b, color.a
    )
}

fn parse_rgba(value: &str) -> Result<Rgba, ()> {
    config::parse_theme_color(value).ok_or(())
}

fn encode_optional_rgba(color: Option<Rgba>) -> String {
    match color {
        Some(color) => encode_rgba(color),
        None => "none".into(),
    }
}

fn parse_optional_rgba(value: &str) -> Result<Option<Rgba>, ()> {
    if value == "none" {
        Ok(None)
    } else {
        parse_rgba(value).map(Some)
    }
}

fn encode_point(point: PhysicalPoint) -> String {
    format!("{},{}", point.x, point.y)
}

fn parse_point(value: &str) -> Result<PhysicalPoint, ()> {
    let (x, y) = value.split_once(',').ok_or(())?;
    Ok(PhysicalPoint::new(parse_i32(x)?, parse_i32(y)?))
}

fn encode_optional_point(point: Option<PhysicalPoint>) -> String {
    match point {
        Some(point) => encode_point(point),
        None => "none".into(),
    }
}

fn parse_optional_point(value: &str) -> Result<Option<PhysicalPoint>, ()> {
    if value == "none" {
        Ok(None)
    } else {
        parse_point(value).map(Some)
    }
}

fn encode_points(points: &[PhysicalPoint]) -> String {
    points
        .iter()
        .map(|point| encode_point(*point))
        .collect::<Vec<_>>()
        .join(";")
}

fn parse_points(value: &str) -> Result<Vec<PhysicalPoint>, ()> {
    if value.is_empty() {
        return Ok(Vec::new());
    }
    value.split(';').map(parse_point).collect()
}

fn encode_controls(controls: &[Option<PhysicalPoint>]) -> String {
    controls
        .iter()
        .map(|control| encode_optional_point(*control))
        .collect::<Vec<_>>()
        .join(";")
}

fn parse_controls(value: &str) -> Result<Vec<Option<PhysicalPoint>>, ()> {
    if value.is_empty() {
        return Ok(Vec::new());
    }
    value.split(';').map(parse_optional_point).collect()
}

fn encode_rect(rect: PhysicalRect) -> String {
    format!("{},{},{},{}", rect.x, rect.y, rect.width, rect.height)
}

fn parse_rect(value: &str) -> Result<PhysicalRect, ()> {
    let mut parts = value.split(',');
    let x = parse_i32(parts.next().ok_or(())?)?;
    let y = parse_i32(parts.next().ok_or(())?)?;
    let width = parse_u32(parts.next().ok_or(())?)?;
    let height = parse_u32(parts.next().ok_or(())?)?;
    if parts.next().is_some() {
        return Err(());
    }
    Ok(PhysicalRect::new(x, y, width, height))
}

fn parse_u32(value: &str) -> Result<u32, ()> {
    value.parse::<u32>().map_err(|_| ())
}

fn parse_u8(value: &str) -> Result<u8, ()> {
    value.parse::<u8>().map_err(|_| ())
}

fn parse_i32(value: &str) -> Result<i32, ()> {
    value.parse::<i32>().map_err(|_| ())
}

fn parse_bool(value: &str) -> Result<bool, ()> {
    match value {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        _ => Err(()),
    }
}

fn parse_f32(value: &str) -> Result<f32, ()> {
    let parsed = value.parse::<f32>().map_err(|_| ())?;
    if parsed.is_finite() {
        Ok(parsed)
    } else {
        Err(())
    }
}

fn parse_shape_kind(value: &str) -> Result<ShapeKind, ()> {
    [ShapeKind::Rect, ShapeKind::Ellipse]
        .into_iter()
        .find(|kind| config::shape_kind_key(*kind) == value)
        .ok_or(())
}

fn parse_line_style(value: &str) -> Result<LineStyle, ()> {
    LineStyle::ALL
        .into_iter()
        .find(|style| config::line_style_key(*style) == value)
        .ok_or(())
}

fn parse_arrow_style(value: &str) -> Result<ArrowStyle, ()> {
    ArrowStyle::ALL
        .into_iter()
        .find(|style| config::arrow_style_key(*style) == value)
        .ok_or(())
}

fn parse_step_format(value: &str) -> Result<StepFormat, ()> {
    StepFormat::ALL
        .into_iter()
        .find(|format| config::step_format_key(*format) == value)
        .ok_or(())
}

fn parse_stroke_mode(value: &str) -> Result<StrokeMode, ()> {
    [StrokeMode::Rect, StrokeMode::Brush]
        .into_iter()
        .find(|mode| config::stroke_mode_key(*mode) == value)
        .ok_or(())
}

fn parse_mosaic_effect(value: &str) -> Result<MosaicEffect, ()> {
    MosaicEffect::ALL
        .into_iter()
        .find(|effect| config::mosaic_effect_key(*effect) == value)
        .ok_or(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(x: i32, y: i32) -> PhysicalPoint {
        PhysicalPoint::new(x, y)
    }

    fn rect(x: i32, y: i32, width: u32, height: u32) -> PhysicalRect {
        PhysicalRect::new(x, y, width, height)
    }

    fn sample_annotations() -> Vec<Annotation> {
        vec![
            Annotation::Shape {
                kind: ShapeKind::Ellipse,
                rect: rect(12, -34, 56, 78),
                color: Rgba::new(0x12, 0x34, 0x56, 0x78),
                thickness: 3.5,
                line_style: LineStyle::DashDot,
                filled: true,
                corner_radius: 8.25,
            },
            Annotation::Spotlight {
                kind: ShapeKind::Rect,
                rect: rect(-10, 20, 300, 400),
                corner_radius: 4.5,
                opacity: 77,
            },
            Annotation::Arrow {
                start: pt(1, 2),
                end: pt(3, 4),
                control: Some(pt(-5, 6)),
                color: Rgba::new(0xAA, 0xBB, 0xCC, 0xDD),
                thickness: 1.0 / 3.0,
                style: ArrowStyle::DimensionArrow,
            },
            Annotation::Polyline {
                points: vec![pt(0, 0), pt(5, -6)],
                controls: vec![Some(pt(2, 2)), None],
                color: Rgba::new(1, 2, 3, 255),
                thickness: 4.0,
                line_style: LineStyle::DashDotDot,
            },
            Annotation::Pen {
                points: vec![pt(-7, 8)],
                color: Rgba::new(9, 8, 7, 6),
                thickness: 2.25,
                line_style: LineStyle::Dot,
            },
            Annotation::Text {
                pos: pt(15, 16),
                text: "中文 \"引号\" \\ 反斜杠\n换行\r回车\t制表".into(),
                color: Rgba::new(0x20, 0x30, 0x40, 0x50),
                font_size: 32,
                bold: true,
                italic: true,
                outline: true,
                background: Some(Rgba::new(0x00, 0x11, 0x22, 0xCC)),
                underline: true,
            },
            Annotation::Label {
                dot: pt(17, 18),
                text: "标签".into(),
                color: Rgba::new(0xFE, 0xDC, 0xBA, 0x98),
                box_color: Rgba::new(0x0A, 0x0B, 0x0C, 0x0D),
                font_px: 18,
            },
            Annotation::Step {
                center: pt(19, 20),
                number: 7,
                format: StepFormat::Chinese,
                color: Rgba::new(0x44, 0x55, 0x66, 0x77),
                size: 48,
            },
            Annotation::Mosaic {
                mode: StrokeMode::Brush,
                rect: rect(21, 22, 23, 24),
                points: vec![pt(25, 26), pt(27, 28)],
                brush_radius: 12.5,
                effect: MosaicEffect::Blur,
                strength: 24,
            },
            Annotation::Restore {
                mode: StrokeMode::Brush,
                rect: rect(29, 30, 31, 32),
                points: vec![pt(33, 34)],
                brush_radius: 9.0,
            },
            Annotation::Watermark {
                text: "仅供内部使用".into(),
                color: Rgba::new(0x88, 0x90, 0x9E, 0xFF),
                font_size: 30,
                opacity: 40,
                angle_deg: -45,
                spacing: 120,
                offset_x: -12,
                offset_y: 34,
            },
        ]
    }

    #[test]
    fn all_eleven_variants_round_trip_with_every_field() {
        let annotations = sample_annotations();
        assert_eq!(annotations.len(), 11);
        let encoded = encode_annotations(&annotations, 42);
        assert_eq!(encoded.lines().next(), Some(SESSION_HEADER));
        assert_eq!(encoded.lines().nth(1), Some("meta\tnext_step=42"));
        let decoded = decode_annotations(&encoded);
        assert_eq!(decoded.next_step, 42);
        assert_eq!(decoded.skipped_unknown, 0);
        assert_eq!(decoded.annotations, annotations);
    }

    #[test]
    fn empty_list_and_next_step_round_trip() {
        for next_step in [0, 1, 9, u32::MAX] {
            let encoded = encode_annotations(&[], next_step);
            assert_eq!(encoded.lines().count(), 2);
            assert_eq!(encoded.lines().next(), Some(SESSION_HEADER));
            assert_eq!(
                encoded.lines().nth(1),
                Some(format!("meta\tnext_step={next_step}").as_str())
            );
            let decoded = decode_annotations(&encoded);
            assert_eq!(decoded.next_step, next_step);
            assert!(decoded.annotations.is_empty());
            assert_eq!(decoded.skipped_unknown, 0);
        }
    }

    #[test]
    fn strings_with_chinese_quotes_backslash_newline_tab_and_empty_round_trip() {
        let special = "中文 \"引号\" \\ 反斜杠\n换行\r回车\t制表\u{08}\u{0C}\u{01}";
        for text in [special, "", "plain", "=", "a=b\tc"] {
            let annotations = vec![
                Annotation::Text {
                    pos: pt(1, 2),
                    text: text.into(),
                    color: DEFAULT_COLOR,
                    font_size: 16,
                    bold: false,
                    italic: false,
                    outline: false,
                    background: None,
                    underline: false,
                },
                Annotation::Label {
                    dot: pt(3, 4),
                    text: text.into(),
                    color: DEFAULT_COLOR,
                    box_color: DEFAULT_BOX_COLOR,
                    font_px: 12,
                },
            ];
            let encoded = encode_annotations(&annotations, 0);
            // 字符串中的制表符/换行不能破坏两行标注结构。
            assert_eq!(encoded.lines().count(), 4, "text = {text:?}");
            assert!(!encoded.contains('\r'), "text = {text:?}");
            let decoded = decode_annotations(&encoded);
            assert_eq!(decoded.skipped_unknown, 0);
            assert_eq!(decoded.annotations, annotations, "text = {text:?}");
        }

        let encoded = encode_annotations(
            &[Annotation::Text {
                pos: pt(0, 0),
                text: special.into(),
                color: DEFAULT_COLOR,
                font_size: 0,
                bold: false,
                italic: false,
                outline: false,
                background: None,
                underline: false,
            }],
            0,
        );
        assert!(encoded.contains("\\t"));
        assert!(encoded.contains("\\n"));
        assert!(encoded.contains("\\r"));
        assert!(encoded.contains("\\\""));
        assert!(encoded.contains("\\\\"));
        assert!(encoded.contains("\\u0001"));
    }

    #[test]
    fn f32_fields_round_trip_exactly() {
        for value in [
            0.0f32,
            1.0,
            -1.0,
            0.1,
            1.0 / 3.0,
            f32::from_bits(1),
            123_456.79,
            f32::MAX,
            f32::MIN,
        ] {
            let annotations = vec![Annotation::Shape {
                kind: ShapeKind::Rect,
                rect: rect(0, 0, 1, 1),
                color: DEFAULT_COLOR,
                thickness: value,
                line_style: LineStyle::Solid,
                filled: false,
                corner_radius: value,
            }];
            let decoded = decode_annotations(&encode_annotations(&annotations, 0));
            assert_eq!(decoded.skipped_unknown, 0);
            assert_eq!(decoded.annotations, annotations, "value = {value:?}");
        }
    }

    #[test]
    fn edge_values_none_and_empty_vecs_round_trip() {
        let annotations = vec![
            Annotation::Arrow {
                start: pt(0, 0),
                end: pt(1, 1),
                control: None,
                color: Rgba::new(0, 0, 0, 0),
                thickness: 0.0,
                style: ArrowStyle::OpenDouble,
            },
            Annotation::Polyline {
                points: vec![],
                controls: vec![],
                color: Rgba::new(0xFF, 0xFF, 0xFF, 0xFF),
                thickness: 1.5,
                line_style: LineStyle::Dash,
            },
            Annotation::Text {
                pos: pt(-1, -2),
                text: String::new(),
                color: Rgba::new(1, 2, 3, 4),
                font_size: 12,
                bold: false,
                italic: false,
                outline: false,
                background: None,
                underline: false,
            },
            Annotation::Mosaic {
                mode: StrokeMode::Rect,
                rect: rect(5, 6, 7, 8),
                points: vec![],
                brush_radius: 0.0,
                effect: MosaicEffect::Pixelate,
                strength: 0,
            },
        ];
        let decoded = decode_annotations(&encode_annotations(&annotations, 3));
        assert_eq!(decoded.next_step, 3);
        assert_eq!(decoded.skipped_unknown, 0);
        assert_eq!(decoded.annotations, annotations);
    }

    #[test]
    fn missing_or_wrong_header_returns_default() {
        assert_eq!(decode_annotations(""), DecodedAnnotations::default());
        assert_eq!(decode_annotations("garbage"), DecodedAnnotations::default());
        assert_eq!(
            decode_annotations("PureShotSession\nmeta\tnext_step=5\n"),
            DecodedAnnotations::default()
        );
        assert_eq!(
            decode_annotations("PureShotSession\t0\nmeta\tnext_step=5\ntext\tpos=1,2\n"),
            DecodedAnnotations::default()
        );
        assert_eq!(
            decode_annotations("PureShotSession\t2\nmeta\tnext_step=5\n"),
            DecodedAnnotations::default()
        );
    }

    #[test]
    fn header_alone_and_crlf_lines_decode() {
        assert_eq!(
            decode_annotations(SESSION_HEADER),
            DecodedAnnotations::default()
        );

        let src =
            format!("{SESSION_HEADER}\r\n\r\nmeta\tnext_step=6\r\nshape\trect=1,2,3,4\r\n\r\n");
        let decoded = decode_annotations(&src);
        assert_eq!(decoded.next_step, 6);
        assert_eq!(decoded.skipped_unknown, 0);
        assert_eq!(decoded.annotations.len(), 1);
        assert_eq!(
            decoded.annotations[0],
            Annotation::Shape {
                kind: ShapeKind::Rect,
                rect: rect(1, 2, 3, 4),
                color: DEFAULT_COLOR,
                thickness: 0.0,
                line_style: LineStyle::Solid,
                filled: false,
                corner_radius: 0.0,
            }
        );
    }

    #[test]
    fn meta_missing_or_bad_value_falls_back_to_zero() {
        let decode_line = |meta: &str| {
            let src = format!("{SESSION_HEADER}\n{meta}\ntext\tpos=1,2\n");
            decode_annotations(&src)
        };
        assert_eq!(decode_line("meta\tnext_step=abc").next_step, 0);
        assert_eq!(decode_line("meta\tnext_step=-1").next_step, 0);
        assert_eq!(decode_line("meta\tnext_step=").next_step, 0);
        assert_eq!(decode_line("meta").next_step, 0);
        assert_eq!(decode_line("meta\tother=x").next_step, 0);
        assert_eq!(decode_line("meta\tnext_step=5\textra=x").next_step, 5);
        assert_eq!(decode_line("").next_step, 0);
        // meta 坏值不增加 skipped_unknown。
        assert_eq!(decode_line("meta\tnext_step=abc").skipped_unknown, 0);
        assert_eq!(decode_line("meta\tnext_step=abc").annotations.len(), 1);
    }

    fn decode_single_line(line: &str) -> DecodedAnnotations {
        let src = format!("{SESSION_HEADER}\nmeta\tnext_step=9\n{line}\n");
        decode_annotations(&src)
    }

    #[test]
    fn unknown_kind_and_bad_rows_are_skipped_and_counted() {
        let bad_lines = [
            // 未知 kind
            "future_kind\tfoo=bar",
            "SHAPE\trect=1,2,3,4",
            // 必要字段缺失
            "shape\tcolor=#FF0000FF",
            "spotlight\tkind=rect",
            "arrow\tstart=1,2",
            "arrow\tend=1,2",
            "polyline\tcontrols=",
            "pen\tcolor=#FF0000FF",
            "text\ttext=\"x\"",
            "label\ttext=\"x\"",
            "step\tnumber=1",
            "mosaic\tpoints=1,2;3,4",
            // 字段值损坏
            "shape\trect=1,2,3",
            "shape\trect=1,2,3,4,5",
            "shape\trect=a,b,c,d",
            "shape\trect=1,2,3,4\tkind=triangle",
            "shape\trect=1,2,3,4\tthickness=abc",
            "shape\trect=1,2,3,4\tthickness=NaN",
            "shape\trect=1,2,3,4\tfilled=yes",
            "shape\trect=1,2,3,4\tline_style=wavy",
            "shape\trect=1,2,3,4\tcolor=#GGGGGG",
            "arrow\tstart=1,2\tend=3,4\tcontrol=some(1,2)",
            "arrow\tstart=1,2\tend=3,4\tstyle=zigzag",
            "polyline\tpoints=1,2;3",
            "polyline\tpoints=1,2;\tcontrols=none",
            "polyline\tpoints=1,2\tcontrols=none;bad",
            "pen\tpoints=1,2\tline_style=double",
            "text\tpos=1,2\ttext=unquoted",
            "text\tpos=1,2\ttext=\"unterminated",
            "text\tpos=1,2\ttext=\"bad\\qescape\"",
            "text\tpos=1,2\ttext=\"\\u12\"",
            "text\tpos=1,2\tbackground=#12345",
            "label\tdot=1,2\tfont_px=-1",
            "step\tcenter=1,2\tformat=roman_numeral",
            "step\tcenter=1,2\tcolor=#12",
            "mosaic\trect=0,0,1,1\tmode=freehand",
            "mosaic\trect=0,0,1,1\teffect=sharpen",
            "mosaic\trect=0,0,1,1\tstrength=99999999999",
            "watermark\topacity=300",
            "watermark\tangle_deg=abc",
            "watermark\ttext=\"ok\"\tbad_token_without_equals",
            "=novalue",
        ];
        for line in bad_lines {
            let decoded = decode_single_line(line);
            assert!(
                decoded.annotations.is_empty(),
                "line should be rejected: {line}"
            );
            assert_eq!(decoded.skipped_unknown, 1, "line = {line}");
            assert_eq!(decoded.next_step, 9, "line = {line}");
        }
    }

    #[test]
    fn valid_rows_degrade_missing_optional_fields_and_ignore_unknown_keys() {
        let decoded = decode_single_line(
            "shape\trect=1,2,3,4\tfuture_field=whatever\n\
             spotlight\trect=5,6,7,8\n\
             arrow\tstart=1,2\tend=3,4\n\
             polyline\tpoints=1,2;3,4\n\
             pen\tpoints=1,2\n\
             text\tpos=1,2\n\
             label\tdot=1,2\n\
             step\tcenter=1,2\n\
             mosaic\trect=1,2,3,4\n\
             watermark",
        );
        assert_eq!(decoded.skipped_unknown, 0);
        assert_eq!(decoded.next_step, 9);
        assert_eq!(
            decoded.annotations,
            vec![
                Annotation::Shape {
                    kind: ShapeKind::Rect,
                    rect: rect(1, 2, 3, 4),
                    color: DEFAULT_COLOR,
                    thickness: 0.0,
                    line_style: LineStyle::Solid,
                    filled: false,
                    corner_radius: 0.0,
                },
                Annotation::Spotlight {
                    kind: ShapeKind::Rect,
                    rect: rect(5, 6, 7, 8),
                    corner_radius: 0.0,
                    opacity: 0,
                },
                Annotation::Arrow {
                    start: pt(1, 2),
                    end: pt(3, 4),
                    control: None,
                    color: DEFAULT_COLOR,
                    thickness: 0.0,
                    style: ArrowStyle::OpenSingle,
                },
                Annotation::Polyline {
                    points: vec![pt(1, 2), pt(3, 4)],
                    controls: vec![],
                    color: DEFAULT_COLOR,
                    thickness: 0.0,
                    line_style: LineStyle::Solid,
                },
                Annotation::Pen {
                    points: vec![pt(1, 2)],
                    color: DEFAULT_COLOR,
                    thickness: 0.0,
                    line_style: LineStyle::Solid,
                },
                Annotation::Text {
                    pos: pt(1, 2),
                    text: String::new(),
                    color: DEFAULT_COLOR,
                    font_size: 0,
                    bold: false,
                    italic: false,
                    outline: false,
                    background: None,
                    underline: false,
                },
                Annotation::Label {
                    dot: pt(1, 2),
                    text: String::new(),
                    color: DEFAULT_COLOR,
                    box_color: DEFAULT_BOX_COLOR,
                    font_px: 0,
                },
                Annotation::Step {
                    center: pt(1, 2),
                    number: 0,
                    format: StepFormat::Arabic,
                    color: DEFAULT_COLOR,
                    size: 0,
                },
                Annotation::Mosaic {
                    mode: StrokeMode::Rect,
                    rect: rect(1, 2, 3, 4),
                    points: vec![],
                    brush_radius: 0.0,
                    effect: MosaicEffect::Pixelate,
                    strength: 0,
                },
                Annotation::Watermark {
                    text: String::new(),
                    color: DEFAULT_COLOR,
                    font_size: 0,
                    opacity: 0,
                    angle_deg: 0,
                    spacing: 0,
                    offset_x: 0,
                    offset_y: 0,
                },
            ]
        );
    }

    #[test]
    fn manually_written_annotation_line_parses_documented_format() {
        let src = "PureShotSession\t1\nmeta\tnext_step=7\n\
                   text\tpos=10,20\ttext=\"你好\\n世界\"\tcolor=#112233FF\tbackground=none\titalic=1\n";
        let decoded = decode_annotations(src);
        assert_eq!(decoded.next_step, 7);
        assert_eq!(decoded.skipped_unknown, 0);
        assert_eq!(
            decoded.annotations,
            vec![Annotation::Text {
                pos: pt(10, 20),
                text: "你好\n世界".into(),
                color: Rgba::new(0x11, 0x22, 0x33, 0xFF),
                font_size: 0,
                bold: false,
                italic: true,
                outline: false,
                background: None,
                underline: false,
            }]
        );
    }

    #[test]
    fn later_duplicate_field_wins_and_blank_fields_are_ignored() {
        let decoded =
            decode_single_line("shape\trect=1,2,3,4\t\trect=9,8,7,6\t\tfilled=true\tfilled=false");
        assert_eq!(decoded.skipped_unknown, 0);
        match &decoded.annotations[..] {
            [Annotation::Shape {
                rect: decoded_rect,
                filled,
                ..
            }] => {
                assert_eq!(*decoded_rect, rect(9, 8, 7, 6));
                assert!(!filled);
            }
            other => panic!("unexpected decoded annotations: {other:?}"),
        }
    }

    #[test]
    fn offset_annotations_shifts_all_coordinates_except_watermark() {
        let mut annotations = vec![
            Annotation::Shape {
                kind: ShapeKind::Rect,
                rect: rect(10, 20, 30, 40),
                color: Rgba::new(1, 2, 3, 4),
                thickness: 2.0,
                line_style: LineStyle::Dash,
                filled: true,
                corner_radius: 3.0,
            },
            Annotation::Spotlight {
                kind: ShapeKind::Ellipse,
                rect: rect(-5, -6, 7, 8),
                corner_radius: 1.0,
                opacity: 50,
            },
            Annotation::Arrow {
                start: pt(1, 2),
                end: pt(3, 4),
                control: Some(pt(5, 6)),
                color: DEFAULT_COLOR,
                thickness: 1.0,
                style: ArrowStyle::OpenSingle,
            },
            Annotation::Arrow {
                start: pt(7, 8),
                end: pt(9, 10),
                control: None,
                color: DEFAULT_COLOR,
                thickness: 1.0,
                style: ArrowStyle::Tapered,
            },
            Annotation::Polyline {
                points: vec![pt(1, 1), pt(2, 2)],
                controls: vec![Some(pt(3, 3)), None],
                color: DEFAULT_COLOR,
                thickness: 1.0,
                line_style: LineStyle::Solid,
            },
            Annotation::Pen {
                points: vec![pt(4, 5), pt(6, 7)],
                color: DEFAULT_COLOR,
                thickness: 1.0,
                line_style: LineStyle::Solid,
            },
            Annotation::Text {
                pos: pt(8, 9),
                text: "t".into(),
                color: DEFAULT_COLOR,
                font_size: 12,
                bold: false,
                italic: false,
                outline: false,
                background: None,
                underline: false,
            },
            Annotation::Label {
                dot: pt(10, 11),
                text: "l".into(),
                color: DEFAULT_COLOR,
                box_color: DEFAULT_BOX_COLOR,
                font_px: 12,
            },
            Annotation::Step {
                center: pt(12, 13),
                number: 1,
                format: StepFormat::Arabic,
                color: DEFAULT_COLOR,
                size: 20,
            },
            Annotation::Mosaic {
                mode: StrokeMode::Brush,
                rect: rect(14, 15, 16, 17),
                points: vec![pt(18, 19)],
                brush_radius: 4.0,
                effect: MosaicEffect::Blur,
                strength: 8,
            },
            Annotation::Restore {
                mode: StrokeMode::Brush,
                rect: rect(14, 15, 16, 17),
                points: vec![pt(18, 19)],
                brush_radius: 4.0,
            },
            Annotation::Watermark {
                text: "w".into(),
                color: DEFAULT_COLOR,
                font_size: 10,
                opacity: 20,
                angle_deg: -30,
                spacing: 40,
                offset_x: 5,
                offset_y: 6,
            },
        ];
        let original_watermark = annotations[11].clone();
        offset_annotations(&mut annotations, 100, -50);

        match &annotations[0] {
            Annotation::Shape {
                rect: r,
                filled,
                corner_radius,
                ..
            } => {
                assert_eq!(*r, rect(110, -30, 30, 40));
                assert!(*filled);
                assert_eq!(*corner_radius, 3.0);
            }
            other => panic!("unexpected shape: {other:?}"),
        }
        match &annotations[1] {
            Annotation::Spotlight { rect: r, .. } => assert_eq!(*r, rect(95, -56, 7, 8)),
            other => panic!("unexpected spotlight: {other:?}"),
        }
        match &annotations[2] {
            Annotation::Arrow {
                start,
                end,
                control,
                ..
            } => {
                assert_eq!(*start, pt(101, -48));
                assert_eq!(*end, pt(103, -46));
                assert_eq!(*control, Some(pt(105, -44)));
            }
            other => panic!("unexpected arrow: {other:?}"),
        }
        match &annotations[3] {
            Annotation::Arrow {
                start,
                end,
                control,
                ..
            } => {
                assert_eq!(*start, pt(107, -42));
                assert_eq!(*end, pt(109, -40));
                assert_eq!(*control, None);
            }
            other => panic!("unexpected arrow without control: {other:?}"),
        }
        match &annotations[4] {
            Annotation::Polyline {
                points, controls, ..
            } => {
                assert_eq!(*points, vec![pt(101, -49), pt(102, -48)]);
                assert_eq!(*controls, vec![Some(pt(103, -47)), None]);
            }
            other => panic!("unexpected polyline: {other:?}"),
        }
        match &annotations[5] {
            Annotation::Pen { points, .. } => {
                assert_eq!(*points, vec![pt(104, -45), pt(106, -43)]);
            }
            other => panic!("unexpected pen: {other:?}"),
        }
        match &annotations[6] {
            Annotation::Text { pos, text, .. } => {
                assert_eq!(*pos, pt(108, -41));
                assert_eq!(text, "t");
            }
            other => panic!("unexpected text: {other:?}"),
        }
        match &annotations[7] {
            Annotation::Label { dot, text, .. } => {
                assert_eq!(*dot, pt(110, -39));
                assert_eq!(text, "l");
            }
            other => panic!("unexpected label: {other:?}"),
        }
        match &annotations[8] {
            Annotation::Step { center, number, .. } => {
                assert_eq!(*center, pt(112, -37));
                assert_eq!(*number, 1);
            }
            other => panic!("unexpected step: {other:?}"),
        }
        match &annotations[9] {
            Annotation::Mosaic {
                rect: r, points, ..
            } => {
                assert_eq!(*r, rect(114, -35, 16, 17));
                assert_eq!(*points, vec![pt(118, -31)]);
            }
            other => panic!("unexpected mosaic: {other:?}"),
        }
        match &annotations[10] {
            Annotation::Restore {
                rect: r,
                points,
                brush_radius,
                ..
            } => {
                assert_eq!(*r, rect(114, -35, 16, 17));
                assert_eq!(*points, vec![pt(118, -31)]);
                assert_eq!(*brush_radius, 4.0);
            }
            other => panic!("unexpected restore: {other:?}"),
        }
        assert_eq!(annotations[11], original_watermark);

        // 零偏移保持不变；空切片不 panic。
        let before = annotations.clone();
        offset_annotations(&mut annotations, 0, 0);
        assert_eq!(annotations, before);
        offset_annotations(&mut [], 3, 4);
    }
}
