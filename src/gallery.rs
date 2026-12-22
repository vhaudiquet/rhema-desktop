//! Markdown image galleries: runs of image-only paragraphs become a
//! compact grid with pages, and a link that repeats the image's alt
//! text is not drawn beside it.

use rune::tok::{radius, space, type_};
use rune::{El, Tx, col, el, icon, row, text};
use rune_kit::Spinner;

use crate::icons;
use crate::palette::{self, Theme};
use crate::state::{App, ViewingImage};

/// One image in a gallery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GalleryItem {
    pub alt: String,
    pub src: String,
}

/// A piece of assistant markdown: ordinary text or a gallery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Segment {
    Markdown(String),
    Gallery(Vec<GalleryItem>),
}

/// Splits `text` into ordinary markdown and gallery runs. Consecutive
/// paragraphs that hold only an image, optionally followed by a link
/// whose label equals the image's alt text, become one gallery. A single
/// such image keeps the markdown image but drops the duplicate link.
pub fn segments(text: &str) -> Vec<Segment> {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut segments = Vec::new();
    let mut markdown = String::new();
    let mut gallery: Vec<GalleryItem> = Vec::new();
    let mut fenced = false;
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        let fence = trimmed.starts_with("```") || trimmed.starts_with("~~~");
        if fenced {
            markdown.push_str(line);
            markdown.push('\n');
            if fence {
                fenced = false;
            }
            i += 1;
            continue;
        }
        if fence {
            flush_gallery(&mut segments, &mut markdown, &mut gallery);
            markdown.push_str(line);
            markdown.push('\n');
            fenced = true;
            i += 1;
            continue;
        }

        if trimmed.is_empty() {
            if gallery.is_empty() {
                markdown.push('\n');
            }
            i += 1;
            continue;
        }

        if let Some((item, had_link)) = parse_image_line(trimmed) {
            // A link on the next line with the same label as the alt
            // text is a caption for the image, not prose.
            let mut consumed_next = false;
            if !had_link {
                if let Some(next) = lines.get(i + 1) {
                    if let Some((label, src)) = parse_link(next.trim()) {
                        if labels_match(&label, &item.alt) && !is_image_source(&src) {
                            consumed_next = true;
                        }
                    }
                }
            }
            if gallery.is_empty() {
                // Keep the markdown before the first image intact.
                if !markdown.trim().is_empty() {
                    segments.push(Segment::Markdown(markdown.trim().to_owned()));
                }
                markdown.clear();
            }
            gallery.push(item);
            i += if consumed_next { 2 } else { 1 };
            continue;
        }

        if let Some((prefix, items)) = parse_prose_image_line(trimmed) {
            flush_gallery(&mut segments, &mut markdown, &mut gallery);
            if !prefix.is_empty() {
                markdown.push_str(&prefix);
                markdown.push('\n');
            }
            if !markdown.trim().is_empty() {
                segments.push(Segment::Markdown(markdown.trim().to_owned()));
                markdown.clear();
            }
            gallery.extend(items);
            i += 1;
            continue;
        }

        flush_gallery(&mut segments, &mut markdown, &mut gallery);
        markdown.push_str(line);
        markdown.push('\n');
        i += 1;
    }

    flush_gallery(&mut segments, &mut markdown, &mut gallery);
    if !markdown.trim().is_empty() {
        segments.push(Segment::Markdown(markdown.trim().to_owned()));
    }
    if segments.is_empty() {
        segments.push(Segment::Markdown(String::new()));
    }
    segments
}

fn flush_gallery(
    segments: &mut Vec<Segment>,
    markdown: &mut String,
    gallery: &mut Vec<GalleryItem>,
) {
    if gallery.is_empty() {
        return;
    }
    if gallery.len() == 1 {
        let item = gallery.remove(0);
        segments.push(Segment::Markdown(format!("![{}]({})", item.alt, item.src)));
        return;
    }
    if !markdown.trim().is_empty() {
        segments.push(Segment::Markdown(markdown.trim().to_owned()));
    }
    markdown.clear();
    segments.push(Segment::Gallery(std::mem::take(gallery)));
}

fn labels_match(label: &str, alt: &str) -> bool {
    !alt.trim().is_empty() && label.trim().eq_ignore_ascii_case(alt.trim())
}

/// Parses a line that is exactly one image, optionally followed by a
/// link whose label matches the image's alt text. Returns the item and
/// whether the line carried such a link.
fn parse_image_line(line: &str) -> Option<(GalleryItem, bool)> {
    if line.starts_with('[') {
        let (alt, src) = parse_link(line)?;
        if !is_image_source(&src) {
            return None;
        }
        return Some((GalleryItem { alt, src }, false));
    }
    if !line.starts_with("![") {
        return None;
    }
    let alt_end = closing(line, 1, '[', ']')?;
    let alt = &line[2..alt_end];
    let after_alt = line[alt_end + 1..].trim_start();
    if !after_alt.starts_with('(') {
        return None;
    }
    let src_end = closing(after_alt, 0, '(', ')')?;
    let raw_src = after_alt[1..src_end].trim();
    let src = source_url(raw_src)?;
    let remainder = after_alt[src_end + 1..].trim();
    if remainder.is_empty() {
        return Some((
            GalleryItem {
                alt: alt.to_owned(),
                src,
            },
            false,
        ));
    }
    let label = parse_link_line(remainder)?;
    if !labels_match(&label, alt) {
        return None;
    }
    Some((
        GalleryItem {
            alt: alt.to_owned(),
            src,
        },
        true,
    ))
}

/// A line that is exactly one markdown link: its label and URL.
fn parse_link(line: &str) -> Option<(String, String)> {
    if !line.starts_with('[') {
        return None;
    }
    let label_end = closing(line, 0, '[', ']')?;
    let label = &line[1..label_end];
    let rest = line[label_end + 1..].trim_start();
    if !rest.starts_with('(') {
        return None;
    }
    let url_end = closing(rest, 0, '(', ')')?;
    if !rest[url_end + 1..].trim().is_empty() {
        return None;
    }
    let src = source_url(&rest[1..url_end])?;
    Some((label.to_owned(), src))
}

/// The label of a line that is exactly one markdown link.
fn parse_link_line(line: &str) -> Option<String> {
    parse_link(line).map(|(label, _)| label)
}

/// Index of the `close` character matching the opener at `open`, with
/// backslash escapes and nested brackets of the same pair.
fn closing(text: &str, open: usize, opener: char, close: char) -> Option<usize> {
    let bytes = text.as_bytes();
    if bytes.get(open) != Some(&(opener as u8)) {
        return None;
    }
    let mut depth = 0usize;
    let mut escaped = false;
    for (index, ch) in text.char_indices().skip_while(|&(i, _)| i < open) {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == opener {
            depth += 1;
        } else if ch == close {
            depth -= 1;
            if depth == 0 {
                return Some(index);
            }
        }
    }
    None
}

/// The URL part of an image destination, dropping an optional title.
fn source_url(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if let Some(rest) = raw.strip_prefix('<') {
        let end = rest.find('>')?;
        return Some(rest[..end].to_owned());
    }
    let end = raw
        .char_indices()
        .find(|&(_, ch)| ch.is_whitespace())
        .map(|(index, _)| index)
        .unwrap_or(raw.len());
    let url = &raw[..end];
    (!url.is_empty()).then(|| url.to_owned())
}

/// Whether a markdown destination names an image file.
fn is_image_source(src: &str) -> bool {
    let src = src.trim();
    if src.is_empty() {
        return false;
    }
    let lower = src.to_ascii_lowercase();
    if lower.starts_with("data:image/") {
        return true;
    }
    let path = src.split(['?', '#']).next().unwrap_or(src);
    let path = path.trim_end_matches('/');
    let Some((_, ext)) = path.rsplit_once('.') else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "svg" | "svgz"
    )
}

/// Rewrites normal markdown links that point at image files into image
/// embeds, so `[shot](shot.png)` renders like `![shot](shot.png)`.
/// Links inside code fences and inline code keep their original text.
pub fn link_images(text: &str) -> String {
    if !text.contains("](") {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut fence: Option<u8> = None;
    for line in text.split_inclusive('\n') {
        let content = line.strip_suffix('\n').unwrap_or(line);
        let trimmed = content.trim_start();
        let fence_char = if trimmed.starts_with("```") {
            Some(b'`')
        } else if trimmed.starts_with("~~~") {
            Some(b'~')
        } else {
            None
        };
        if let Some(open) = fence {
            out.push_str(line);
            if fence_char == Some(open) {
                fence = None;
            }
            continue;
        }
        if let Some(open) = fence_char {
            fence = Some(open);
            out.push_str(line);
            continue;
        }
        out.push_str(&link_images_line(content));
        if line.ends_with('\n') {
            out.push('\n');
        }
    }
    out
}

struct LineImage {
    start: usize,
    end: usize,
    alt: String,
    src: String,
    embedded: bool,
}

fn link_images_line(line: &str) -> String {
    if !line.contains("](") {
        return line.to_owned();
    }
    let images = line_images(line);
    if !images.iter().any(|image| !image.embedded) {
        return line.to_owned();
    }
    let mut out = String::with_capacity(line.len() + 1);
    let mut cursor = 0;
    for image in images {
        if image.embedded {
            continue;
        }
        out.push_str(&line[cursor..image.start]);
        out.push('!');
        cursor = image.start;
    }
    out.push_str(&line[cursor..]);
    out
}

/// Image embeds and normal links to image files in one line, skipping
/// inline code spans and links that wrap an image.
fn line_images(line: &str) -> Vec<LineImage> {
    let bytes = line.as_bytes();
    let mut images = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let start = i;
            while i < bytes.len() && bytes[i] == b'`' {
                i += 1;
            }
            let run = i - start;
            while i < bytes.len() {
                if bytes[i] == b'`' {
                    let close_start = i;
                    while i < bytes.len() && bytes[i] == b'`' {
                        i += 1;
                    }
                    if i - close_start == run {
                        break;
                    }
                } else {
                    let ch = line[i..].chars().next().expect("index is in bounds");
                    i += ch.len_utf8();
                }
            }
            continue;
        }
        if bytes[i] == b'!' && bytes.get(i + 1) == Some(&b'[') {
            let escaped = i > 0 && bytes[i - 1] == b'\\';
            if !escaped && let Some((end, alt, src)) = inline_image_at(line, i) {
                images.push(LineImage {
                    start: i,
                    end,
                    alt,
                    src,
                    embedded: true,
                });
                i = end;
                continue;
            }
        }
        if bytes[i] == b'[' {
            let escaped = i > 0 && bytes[i - 1] == b'\\';
            let preceded_by_bang = i > 0 && bytes[i - 1] == b'!';
            if !escaped
                && !preceded_by_bang
                && let Some((end, label, src)) = inline_link_at(line, i)
            {
                if is_image_source(&src) && !label.contains("![") {
                    images.push(LineImage {
                        start: i,
                        end,
                        alt: label,
                        src,
                        embedded: false,
                    });
                }
                i = end;
                continue;
            }
        }
        let ch = line[i..].chars().next().expect("index is in bounds");
        i += ch.len_utf8();
    }
    images
}

/// Parses the inline image whose `!` is at `bang` in `line`, returning
/// its exclusive end, alt text, and destination URL.
fn inline_image_at(line: &str, bang: usize) -> Option<(usize, String, String)> {
    let bracket = bang + 1;
    let alt_end = closing(line, bracket, '[', ']')?;
    let alt = line[bracket + 1..alt_end].to_owned();
    let after = &line[alt_end + 1..];
    let rest = after.trim_start();
    if !rest.starts_with('(') {
        return None;
    }
    let paren = line.len() - rest.len();
    let url_end = closing(line, paren, '(', ')')?;
    let src = source_url(&line[paren + 1..url_end])?;
    Some((url_end + 1, alt, src))
}

/// Parses the inline link whose `[` is at `open` in `line`, returning
/// its exclusive end, label, and destination URL.
fn inline_link_at(line: &str, open: usize) -> Option<(usize, String, String)> {
    let label_end = closing(line, open, '[', ']')?;
    let label = line[open + 1..label_end].to_owned();
    let after = &line[label_end + 1..];
    let rest = after.trim_start();
    if !rest.starts_with('(') {
        return None;
    }
    let paren = line.len() - rest.len();
    let url_end = closing(line, paren, '(', ')')?;
    let src = source_url(&line[paren + 1..url_end])?;
    Some((url_end + 1, label, src))
}

/// A plain prose line holding one or more image links separated by
/// punctuation, such as `Preview shots: [light](a.png), [dark](b.png).`
/// Returns its leading prose and the images to show below it.
fn parse_prose_image_line(line: &str) -> Option<(String, Vec<GalleryItem>)> {
    if is_structural_line(line) {
        return None;
    }
    let images = line_images(line);
    if images.is_empty() {
        return None;
    }
    let prefix = line[..images[0].start].trim_end();
    let mut cursor = images[0].end;
    for image in &images[1..] {
        if !is_separator_gap(&line[cursor..image.start]) {
            return None;
        }
        cursor = image.end;
    }
    if !is_trailing_punctuation(&line[cursor..]) {
        return None;
    }
    let items = images
        .into_iter()
        .map(|image| GalleryItem {
            alt: image.alt,
            src: image.src,
        })
        .collect();
    Some((prefix.to_owned(), items))
}

fn is_structural_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    if trimmed.starts_with('#')
        || trimmed.starts_with('>')
        || trimmed.starts_with('|')
        || trimmed.starts_with("- ")
        || trimmed.starts_with("* ")
        || trimmed.starts_with("+ ")
    {
        return true;
    }
    let bytes = trimmed.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    i > 0 && matches!(bytes.get(i), Some(b'.' | b')'))
}

fn is_separator_gap(gap: &str) -> bool {
    let gap = gap.trim();
    if gap.is_empty() {
        return true;
    }
    let core = gap.trim_matches(|ch: char| {
        ch.is_whitespace()
            || matches!(
                ch,
                ',' | ';' | ':' | '&' | '+' | '/' | '|' | '-' | '\u{2013}' | '\u{2014}'
            )
    });
    core.is_empty() || core.eq_ignore_ascii_case("and") || core.eq_ignore_ascii_case("or")
}

fn is_trailing_punctuation(tail: &str) -> bool {
    let tail = tail.trim();
    tail.is_empty()
        || tail.chars().all(|ch| {
            ch.is_whitespace()
                || matches!(
                    ch,
                    '.' | ',' | ';' | ':' | '!' | '?' | ')' | ']' | '}' | '\u{2026}'
                )
        })
}

const SMALL_MAX_SIDE: f32 = 96.0;
const BIG_MAX_WIDTH: f32 = 560.0;
const BIG_MAX_HEIGHT: f32 = 320.0;
const TILE_MIN_SIDE: f32 = 48.0;
const PAGE_MAX_WIDTH: f32 = 600.0;
const SMALL_MAX_ROWS: usize = 2;
const PLACEHOLDER_WIDTH: f32 = 96.0;
const PLACEHOLDER_HEIGHT: f32 = 72.0;

#[derive(Clone, Copy, Debug, PartialEq)]
struct TileMetrics {
    tile_width: f32,
    tile_height: f32,
    image_width: f32,
    image_height: f32,
    small: bool,
}

fn loaded_metrics([width, height]: [u32; 2]) -> TileMetrics {
    let width = width.max(1) as f32;
    let height = height.max(1) as f32;
    let small = width.max(height) <= SMALL_MAX_SIDE;
    let scale = if small {
        1.0
    } else {
        (BIG_MAX_WIDTH / width)
            .min(BIG_MAX_HEIGHT / height)
            .min(1.0)
    };
    let image_width = width * scale;
    let image_height = height * scale;
    TileMetrics {
        tile_width: image_width.max(TILE_MIN_SIDE),
        tile_height: image_height.max(TILE_MIN_SIDE),
        image_width,
        image_height,
        small,
    }
}

fn placeholder_metrics() -> TileMetrics {
    TileMetrics {
        tile_width: PLACEHOLDER_WIDTH,
        tile_height: PLACEHOLDER_HEIGHT,
        image_width: PLACEHOLDER_WIDTH,
        image_height: PLACEHOLDER_HEIGHT,
        small: true,
    }
}

fn loaded_size(s: &App, item: &GalleryItem, reference: &str) -> Option<[u32; 2]> {
    let cache = s.images.as_ref()?;
    let image = s
        .markdown_images
        .image_for(cache, &s.cfg.workspace, &item.src, reference)?;
    if image.is_ready() && image.error().is_none() {
        image.size()
    } else {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Cell {
    index: usize,
    width: f32,
    height: f32,
    small: bool,
}

/// Packs tiles into pages. Small images share rows and pages until the
/// page width or row limit is reached; larger images get a page each.
fn paginate(cells: &[Cell]) -> Vec<Vec<Vec<usize>>> {
    let mut pages: Vec<Vec<Vec<usize>>> = Vec::new();
    let mut page: Vec<Vec<usize>> = Vec::new();
    let mut row_width = 0.0f32;
    let mut row_items = 0usize;

    for cell in cells {
        if !cell.small {
            if !page.is_empty() {
                pages.push(std::mem::take(&mut page));
            }
            pages.push(vec![vec![cell.index]]);
            row_width = 0.0;
            row_items = 0;
            continue;
        }
        let needed = if row_items == 0 {
            cell.width
        } else {
            row_width + space::S2 + cell.width
        };
        if row_items > 0 && needed > PAGE_MAX_WIDTH {
            if page.len() >= SMALL_MAX_ROWS {
                pages.push(std::mem::take(&mut page));
            }
            row_width = 0.0;
            row_items = 0;
        }
        if row_items == 0 {
            if page.len() >= SMALL_MAX_ROWS {
                pages.push(std::mem::take(&mut page));
            }
            page.push(Vec::new());
        }
        page.last_mut()
            .expect("a row was just opened")
            .push(cell.index);
        row_width = if row_items == 0 {
            cell.width
        } else {
            row_width + space::S2 + cell.width
        };
        row_items += 1;
    }
    if !page.is_empty() {
        pages.push(page);
    }
    if pages.is_empty() {
        pages.push(Vec::new());
    }
    pages
}

/// The gallery element for one run of images.
pub fn view(s: &App, t: &Theme, items: &[GalleryItem], key: &str) -> El {
    let cells: Vec<Cell> = items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let metrics = loaded_size(s, item, key)
                .map(loaded_metrics)
                .unwrap_or_else(placeholder_metrics);
            Cell {
                index,
                width: metrics.tile_width,
                height: metrics.tile_height,
                small: metrics.small,
            }
        })
        .collect();
    let pages = paginate(&cells);
    let page_count = pages.len();
    let page = s
        .gallery_pages
        .get(key)
        .copied()
        .unwrap_or(0)
        .min(page_count - 1);

    let mut block = col()
        .key(format!("{key}-gallery"))
        .w_full()
        .gap(space::S2)
        .px(space::S3)
        .py(space::S2)
        .radius(radius::MD)
        .fill(t.surface)
        .border(1.0, t.border);

    for (row_index, row_indices) in pages[page].iter().enumerate() {
        let mut image_row = row()
            .key(format!("{key}-row-{row_index}"))
            .w_full()
            .gap(space::S2)
            .items_center()
            .justify_center()
            .flex_wrap();
        for &index in row_indices {
            image_row = image_row.child(tile(
                s,
                t,
                &items[index],
                format!("{key}-tile-{index}"),
                key,
            ));
        }
        block = block.child(image_row);
    }

    if page_count > 1 {
        block = block.child(pager(t, key, page, page_count));
    }
    block
}

fn tile(s: &App, t: &Theme, item: &GalleryItem, key: String, reference: &str) -> El {
    let alt = if item.alt.trim().is_empty() {
        "Enlarge image".to_owned()
    } else {
        item.alt.clone()
    };
    let loaded = s.images.as_ref().and_then(|cache| {
        s.markdown_images
            .image_for(cache, &s.cfg.workspace, &item.src, reference)
            .filter(|image| image.is_ready() && image.error().is_none())
            .and_then(|image| Some((image.size()?, image)))
    });

    if let Some(([width, height], image)) = loaded {
        let metrics = loaded_metrics([width, height]);
        let pixels = image.pixels().clone();
        let preview_pixels = pixels.clone();
        let natural = [width.max(1) as f32, height.max(1) as f32];
        let mut tile = el()
            .key(key)
            .size(metrics.tile_width, metrics.tile_height)
            .center()
            .radius(radius::SM)
            .fill(t.ground)
            .border(1.0, t.border)
            .hover(t.border_strong)
            .focusable(true)
            .role("button")
            .label(alt.clone())
            .on_press(move |s: &mut App, _tx: &mut Tx| {
                s.open_image(ViewingImage {
                    alt: alt.clone(),
                    pixels: preview_pixels.clone(),
                    natural,
                });
            })
            .child(
                el().size(metrics.image_width, metrics.image_height)
                    .pixels(&pixels),
            );
        if s.prefs.active_environment.is_none()
            && let Some(path) = crate::images::local_path(&s.cfg.workspace, &item.src)
        {
            tile = tile.image_menu(rune::ImageMenu::new(&image).save_path(path));
        }
        return tile;
    }

    let loading = s.markdown_images.is_loading(&s.cfg.workspace, &item.src);
    let failed = s.markdown_images.is_failed(&s.cfg.workspace, &item.src);
    let mut placeholder = el()
        .key(key)
        .size(PLACEHOLDER_WIDTH, PLACEHOLDER_HEIGHT)
        .center()
        .radius(radius::SM)
        .fill(t.ground)
        .border(1.0, t.border);
    if loading {
        placeholder = placeholder.child(
            Spinner::new()
                .size(16.0)
                .color(t.text3)
                .build(&palette::kit(*t)),
        );
    } else {
        let label = if failed {
            "Image unavailable".to_owned()
        } else if item.alt.trim().is_empty() {
            "Image".to_owned()
        } else {
            item.alt.clone()
        };
        placeholder = placeholder.child(
            text(label)
                .font(type_::LABEL)
                .color(t.text3)
                .wrap_anywhere(),
        );
    }
    placeholder
}

fn pager(t: &Theme, key: &str, page: usize, pages: usize) -> El {
    let previous_key = key.to_owned();
    let next_key = key.to_owned();
    row()
        .key(format!("{key}-pager"))
        .w_full()
        .gap(space::S2)
        .items_center()
        .justify_center()
        .child(pager_button(
            format!("{key}-prev"),
            "Previous image page",
            &icons::CHEVRON_LEFT,
            page > 0,
            t,
            move |s: &mut App| {
                s.gallery_pages
                    .insert(previous_key.clone(), page.saturating_sub(1));
            },
        ))
        .child(
            text(format!("{} / {}", page + 1, pages))
                .font(crate::view::mono_ui())
                .color(t.text3),
        )
        .child(pager_button(
            format!("{key}-next"),
            "Next image page",
            &icons::CHEVRON_RIGHT,
            page + 1 < pages,
            t,
            move |s: &mut App| {
                s.gallery_pages.insert(next_key.clone(), page + 1);
            },
        ))
}

fn pager_button(
    key: String,
    label: &'static str,
    glyph: &'static rune::Icon,
    enabled: bool,
    t: &Theme,
    press: impl Fn(&mut App) + 'static,
) -> El {
    let mut button = el()
        .key(key)
        .role("button")
        .label(label)
        .size(26.0, 26.0)
        .center()
        .radius(radius::SM)
        .fill(t.ground)
        .border(1.0, t.border);
    if enabled {
        button = button
            .hover(t.border_strong)
            .focusable(true)
            .on_press(move |s: &mut App| press(s))
            .child(icon(glyph, 14.0).color(t.text2));
    } else {
        button = button.child(icon(glyph, 14.0).color(t.text3.alpha(0.4)));
    }
    button
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consecutive_image_paragraphs_form_a_gallery() {
        let text = "![cpu](https://img/cpu.svg) [cpu](https://lucide.dev/cpu)\n\n![boxes](https://img/boxes.svg) [boxes](https://lucide.dev/boxes)\n";
        let segments = segments(text);
        assert_eq!(
            segments,
            vec![Segment::Gallery(vec![
                GalleryItem {
                    alt: "cpu".into(),
                    src: "https://img/cpu.svg".into()
                },
                GalleryItem {
                    alt: "boxes".into(),
                    src: "https://img/boxes.svg".into()
                },
            ])]
        );
    }

    #[test]
    fn a_single_image_with_a_matching_link_drops_the_link() {
        let segments =
            segments("Look:\n\n![cpu](https://img/cpu.svg) [cpu](https://lucide.dev/cpu)\n\nDone.");
        assert_eq!(
            segments,
            vec![
                Segment::Markdown("Look:".into()),
                Segment::Markdown("![cpu](https://img/cpu.svg)".into()),
                Segment::Markdown("Done.".into()),
            ]
        );
    }

    #[test]
    fn prose_between_images_breaks_the_gallery() {
        let text = "![a](a.png)\n\n![b](b.png)\n\nText between.\n\n![c](c.png)\n\n![d](d.png)";
        let segments = segments(text);
        assert_eq!(
            segments,
            vec![
                Segment::Gallery(vec![
                    GalleryItem {
                        alt: "a".into(),
                        src: "a.png".into()
                    },
                    GalleryItem {
                        alt: "b".into(),
                        src: "b.png".into()
                    },
                ]),
                Segment::Markdown("Text between.".into()),
                Segment::Gallery(vec![
                    GalleryItem {
                        alt: "c".into(),
                        src: "c.png".into()
                    },
                    GalleryItem {
                        alt: "d".into(),
                        src: "d.png".into()
                    },
                ]),
            ]
        );
    }

    #[test]
    fn a_link_with_a_different_label_stays_markdown() {
        let text = "![cpu](https://img/cpu.svg) [Open the icon page](https://lucide.dev/cpu)\n\n![boxes](https://img/boxes.svg) [boxes](https://lucide.dev/boxes)";
        let segments = segments(text);
        assert!(
            segments
                .iter()
                .all(|segment| matches!(segment, Segment::Markdown(_)))
        );
        let joined = segments
            .iter()
            .filter_map(|segment| match segment {
                Segment::Markdown(md) => Some(md.as_str()),
                Segment::Gallery(_) => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("Open the icon page"));
        assert!(joined.contains("![boxes](https://img/boxes.svg)"));
    }

    #[test]
    fn image_lines_in_fences_stay_markdown() {
        let text = "```md\n![a](a.png)\n\n![b](b.png)\n```";
        let segments = segments(text);
        assert_eq!(segments, vec![Segment::Markdown(text.into())]);
    }

    #[test]
    fn a_link_on_the_next_line_is_dropped_too() {
        let text = "![cpu](https://img/cpu.svg)\n[cpu](https://lucide.dev/cpu)";
        let segments = segments(text);
        assert_eq!(
            segments,
            vec![Segment::Markdown("![cpu](https://img/cpu.svg)".into())]
        );
    }

    #[test]
    fn prose_links_to_images_become_a_gallery_after_their_label() {
        let segments = segments("Preview shots: [light](a.png), [dark](b.png).");
        assert_eq!(
            segments,
            vec![
                Segment::Markdown("Preview shots:".into()),
                Segment::Gallery(vec![
                    GalleryItem {
                        alt: "light".into(),
                        src: "a.png".into()
                    },
                    GalleryItem {
                        alt: "dark".into(),
                        src: "b.png".into()
                    },
                ]),
            ]
        );
    }

    #[test]
    fn standalone_image_links_join_a_gallery() {
        let segments = segments("[a](a.png)\n\n[b](b.png)");
        assert_eq!(
            segments,
            vec![Segment::Gallery(vec![
                GalleryItem {
                    alt: "a".into(),
                    src: "a.png".into()
                },
                GalleryItem {
                    alt: "b".into(),
                    src: "b.png".into()
                },
            ])]
        );
    }

    #[test]
    fn link_images_rewrites_image_links_only() {
        let text = "[shot](a.png) and [page](https://example.com/a) and [doc](https://example.com/a.png.html)";
        assert_eq!(
            link_images(text),
            "![shot](a.png) and [page](https://example.com/a) and [doc](https://example.com/a.png.html)"
        );
    }

    #[test]
    fn link_images_handles_titles_queries_data_urls_and_code() {
        let text = "```md\n[shot](a.png)\n```\n\nUse `[shot](a.png)` and [query](https://example.com/y.JPG?w=1 \"t\") and [data](data:image/png;base64,abc).";
        assert_eq!(
            link_images(text),
            "```md\n[shot](a.png)\n```\n\nUse `[shot](a.png)` and ![query](https://example.com/y.JPG?w=1 \"t\") and ![data](data:image/png;base64,abc)."
        );
    }

    #[test]
    fn existing_images_and_linked_images_are_left_alone() {
        let text = "![alt](a.png) and [![inner](a.png)](https://example.com)";
        assert_eq!(link_images(text), text);
    }

    #[test]
    fn prose_with_existing_image_embeds_is_split_the_same_way() {
        let segments = segments("Preview: ![a](a.png), ![b](b.png).");
        assert_eq!(
            segments,
            vec![
                Segment::Markdown("Preview:".into()),
                Segment::Gallery(vec![
                    GalleryItem {
                        alt: "a".into(),
                        src: "a.png".into()
                    },
                    GalleryItem {
                        alt: "b".into(),
                        src: "b.png".into()
                    },
                ]),
            ]
        );
    }

    fn small_cell(index: usize) -> Cell {
        Cell {
            index,
            width: 48.0,
            height: 48.0,
            small: true,
        }
    }

    fn big_cell(index: usize) -> Cell {
        Cell {
            index,
            width: 400.0,
            height: 300.0,
            small: false,
        }
    }

    #[test]
    fn eight_small_icons_share_one_page() {
        let cells: Vec<Cell> = (0..8).map(small_cell).collect();
        assert_eq!(paginate(&cells), vec![vec![(0..8).collect::<Vec<_>>()]]);
    }

    #[test]
    fn big_images_get_a_page_each() {
        let cells = vec![big_cell(0), big_cell(1)];
        assert_eq!(paginate(&cells), vec![vec![vec![0]], vec![vec![1]]]);
    }

    #[test]
    fn small_icons_wrap_rows_and_spill_to_the_next_page() {
        let cells: Vec<Cell> = (0..21).map(small_cell).collect();
        assert_eq!(
            paginate(&cells),
            vec![
                vec![(0..10).collect::<Vec<_>>(), (10..20).collect::<Vec<_>>()],
                vec![vec![20]],
            ]
        );
    }

    #[test]
    fn mixed_sizes_split_pages() {
        let cells = vec![small_cell(0), small_cell(1), big_cell(2), small_cell(3)];
        assert_eq!(
            paginate(&cells),
            vec![vec![vec![0, 1]], vec![vec![2]], vec![vec![3]]]
        );
    }

    #[test]
    fn small_icons_keep_their_natural_size_and_big_images_are_capped() {
        let icon = loaded_metrics([24, 24]);
        assert!(icon.small);
        assert_eq!((icon.tile_width, icon.tile_height), (48.0, 48.0));
        assert_eq!((icon.image_width, icon.image_height), (24.0, 24.0));

        let photo = loaded_metrics([1000, 800]);
        assert!(!photo.small);
        assert_eq!((photo.tile_width, photo.tile_height), (400.0, 320.0));
    }
}
