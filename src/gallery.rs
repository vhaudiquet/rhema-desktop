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
                    if let Some(label) = parse_link_line(next.trim()) {
                        if labels_match(&label, &item.alt) {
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

/// The label of a line that is exactly one markdown link.
fn parse_link_line(line: &str) -> Option<String> {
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
    Some(label.to_owned())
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

const PER_ROW: usize = 3;
const PER_PAGE: usize = PER_ROW * 2;
const TILE_MAX_WIDTH: f32 = 160.0;
const TILE_MAX_HEIGHT: f32 = 120.0;
const TILE_MIN_SIDE: f32 = 48.0;
const PLACEHOLDER_WIDTH: f32 = 96.0;
const PLACEHOLDER_HEIGHT: f32 = 72.0;

fn tile_size([width, height]: [u32; 2]) -> (f32, f32) {
    let width = width.max(1) as f32;
    let height = height.max(1) as f32;
    let scale = (TILE_MAX_WIDTH / width)
        .min(TILE_MAX_HEIGHT / height)
        .min(1.0);
    (width * scale, height * scale)
}

/// The gallery element for one run of images.
pub fn view(s: &App, t: &Theme, items: &[GalleryItem], key: &str) -> El {
    let pages = items.len().div_ceil(PER_PAGE).max(1);
    let page = s
        .gallery_pages
        .get(key)
        .copied()
        .unwrap_or(0)
        .min(pages - 1);
    let start = page * PER_PAGE;
    let end = (start + PER_PAGE).min(items.len());

    let mut block = col()
        .key(format!("{key}-gallery"))
        .w_full()
        .gap(space::S2)
        .px(space::S3)
        .py(space::S2)
        .radius(radius::MD)
        .fill(t.surface)
        .border(1.0, t.border);

    for (row_index, chunk) in items[start..end].chunks(PER_ROW).enumerate() {
        let mut image_row = row()
            .key(format!("{key}-row-{row_index}"))
            .w_full()
            .gap(space::S2)
            .items_center()
            .justify_center();
        for (column, item) in chunk.iter().enumerate() {
            let index = start + row_index * PER_ROW + column;
            image_row = image_row.child(tile(s, t, item, format!("{key}-tile-{index}")));
        }
        block = block.child(image_row);
    }

    if pages > 1 {
        block = block.child(pager(t, key, page, pages));
    }
    block
}

fn tile(s: &App, t: &Theme, item: &GalleryItem, key: String) -> El {
    let alt = if item.alt.trim().is_empty() {
        "Enlarge image".to_owned()
    } else {
        item.alt.clone()
    };
    let loaded = s.images.as_ref().and_then(|cache| {
        s.markdown_images
            .image(cache, &s.cfg.workspace, &item.src)
            .filter(|image| image.is_ready() && image.error().is_none())
            .and_then(|image| Some((image.size()?, image)))
    });

    if let Some(([width, height], image)) = loaded {
        let (width, height) = tile_size([width, height]);
        let pixels = image.pixels().clone();
        let preview_pixels = pixels.clone();
        let natural = [
            image.size().map(|size| size[0]).unwrap_or(1).max(1) as f32,
            image.size().map(|size| size[1]).unwrap_or(1).max(1) as f32,
        ];
        let mut tile = el()
            .key(key)
            .size(width.max(TILE_MIN_SIDE), height.max(TILE_MIN_SIDE))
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
            .child(el().size(width, height).pixels(&pixels));
        if let Some(path) = crate::images::local_path(&s.cfg.workspace, &item.src) {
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
}
