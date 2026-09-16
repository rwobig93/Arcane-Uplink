//! Deterministic PDF output for reports (item 5-4 step 5).
//!
//! [`PdfDocument`] is a small paginating text/table renderer built directly on
//! `pdf-writer` (MIT OR Apache-2.0, pure Rust, no C dependency and no font
//! file). It renders from a report's own model, exactly like the HTML path, so
//! the two outputs never drift apart.
//!
//! Two properties are deliberate:
//!
//! * **Deterministic.** Identical input produces byte-identical output. No
//!   creation or modification date is written, the file identifier is pinned to
//!   zeros, and layout is pure integer/`f32` arithmetic over the input - so a
//!   report can be diffed, checksummed or signed.
//! * **No embedded font.** Text uses the base-14 `Courier` faces every PDF
//!   reader ships built in. They are fixed pitch (every glyph is exactly
//!   600/1000 em), so column widths, wrapping and page breaks are computed
//!   exactly without a font metrics table - and nothing binary is shipped.

use pdf_writer::{Content, Finish, Name, Pdf, Rect, Ref, Str, TextStr};

/// A4 in PDF points (1/72").
const PAGE_WIDTH: f32 = 595.0;
const PAGE_HEIGHT: f32 = 842.0;
const MARGIN: f32 = 48.0;
/// Space reserved above the bottom margin for the page footer.
const FOOTER_BAND: f32 = 24.0;
const BODY_SIZE: f32 = 9.0;
const HEADING_SIZE: f32 = 15.0;
const FOOTER_SIZE: f32 = 8.0;
/// Baseline-to-baseline distance as a multiple of the font size.
const LINE_SPACING: f32 = 1.45;
/// Every glyph of a Courier face is 600/1000 em wide.
const CHAR_WIDTH_EM: f32 = 0.6;
/// Spaces between two table columns.
const COLUMN_GAP: usize = 2;
const MIN_COLUMN: usize = 3;

/// One of the base-14 fixed-pitch faces - never an embedded font file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Face {
    Regular,
    Bold,
}

impl Face {
    fn base_font(self) -> &'static [u8] {
        match self {
            Face::Regular => b"Courier",
            Face::Bold => b"Courier-Bold",
        }
    }

    /// The name this face is registered under in a page's resources.
    fn resource(self) -> &'static [u8] {
        match self {
            Face::Regular => b"F1",
            Face::Bold => b"F2",
        }
    }
}

/// What a line is, which decides how a page break treats it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Body,
    /// Repeated at the top of every page the table continues onto.
    TableHead,
    TableRow,
}

/// One laid-out line of text.
#[derive(Debug, Clone, PartialEq)]
struct Line {
    text: String,
    face: Face,
    size: f32,
    role: Role,
    highlight: bool,
}

impl Line {
    fn advance(&self) -> f32 {
        self.size * LINE_SPACING
    }
}

/// A line with its baseline resolved on a page.
#[derive(Debug, Clone, PartialEq)]
struct Placed {
    line: Line,
    baseline: f32,
}

/// A paginating, fixed-pitch PDF document built from headings, text and tables.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PdfDocument {
    title: String,
    lines: Vec<Line>,
}

impl PdfDocument {
    /// A new document; `title` is document metadata, not a printed line.
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            lines: Vec::new(),
        }
    }

    /// A bold heading, wrapped to the page width.
    pub fn heading(&mut self, text: &str) -> &mut Self {
        self.wrapped(text, Face::Bold, HEADING_SIZE)
    }

    /// Body text, wrapped to the page width.
    pub fn paragraph(&mut self, text: &str) -> &mut Self {
        self.wrapped(text, Face::Regular, BODY_SIZE)
    }

    /// One body line of vertical space.
    pub fn blank(&mut self) -> &mut Self {
        self.push(String::new(), Face::Regular, BODY_SIZE, Role::Body, false)
    }

    /// A table laid out in fixed-pitch columns. `highlighted` emphasises rows
    /// by index; a missing entry is not highlighted. The header row repeats on
    /// every page the table spills onto.
    pub fn table(
        &mut self,
        headers: &[String],
        rows: &[Vec<String>],
        highlighted: &[bool],
    ) -> &mut Self {
        if headers.is_empty() {
            return self;
        }
        let widths = column_widths(headers, rows);
        let rule: String = "-".repeat(line_width(&widths));
        self.push(
            format_row(headers, &widths),
            Face::Bold,
            BODY_SIZE,
            Role::TableHead,
            false,
        );
        self.push(rule, Face::Regular, BODY_SIZE, Role::TableHead, false);
        for (index, row) in rows.iter().enumerate() {
            self.push(
                format_row(row, &widths),
                Face::Regular,
                BODY_SIZE,
                Role::TableRow,
                highlighted.get(index).copied().unwrap_or(false),
            );
        }
        self
    }

    /// The finished PDF bytes. Identical input gives identical bytes.
    pub fn render(&self) -> Vec<u8> {
        let pages = self.paginate();
        let mut pdf = Pdf::new();
        // Pinned rather than derived from the clock or a random source: the
        // trailer is the usual place a PDF stops being reproducible.
        pdf.set_file_id((vec![0; 16], vec![0; 16]));

        let catalog_id = Ref::new(1);
        let page_tree_id = Ref::new(2);
        let info_id = Ref::new(3);
        let regular_id = Ref::new(4);
        let bold_id = Ref::new(5);
        // Each page owns two ids: the page dictionary and its content stream.
        let page_ids: Vec<Ref> = (0..pages.len())
            .map(|index| Ref::new(6 + 2 * index as i32))
            .collect();

        pdf.catalog(catalog_id).pages(page_tree_id);
        // Title only - `/CreationDate` and `/ModDate` are exactly what would
        // make two renders of the same report differ.
        pdf.document_info(info_id).title(TextStr(&self.title));
        pdf.pages(page_tree_id)
            .kids(page_ids.iter().copied())
            .count(page_ids.len() as i32);
        for (id, face) in [(regular_id, Face::Regular), (bold_id, Face::Bold)] {
            pdf.type1_font(id)
                .base_font(Name(face.base_font()))
                .encoding_predefined(Name(b"WinAnsiEncoding"));
        }

        for (index, lines) in pages.iter().enumerate() {
            let page_id = page_ids[index];
            let content_id = Ref::new(page_id.get() + 1);
            let mut page = pdf.page(page_id);
            page.parent(page_tree_id)
                .media_box(Rect::new(0.0, 0.0, PAGE_WIDTH, PAGE_HEIGHT))
                .contents(content_id);
            page.resources()
                .fonts()
                .pair(Name(Face::Regular.resource()), regular_id)
                .pair(Name(Face::Bold.resource()), bold_id);
            page.finish();
            let content = draw(lines, index + 1, pages.len());
            pdf.stream(content_id, &content);
        }

        pdf.finish()
    }

    fn wrapped(&mut self, text: &str, face: Face, size: f32) -> &mut Self {
        for line in wrap(text, columns_per_line(size)) {
            self.push(line, face, size, Role::Body, false);
        }
        self
    }

    fn push(
        &mut self,
        text: String,
        face: Face,
        size: f32,
        role: Role,
        highlight: bool,
    ) -> &mut Self {
        let columns = columns_per_line(size);
        let text = if text.chars().count() > columns {
            text.chars().take(columns).collect()
        } else {
            text
        };
        self.lines.push(Line {
            text,
            face,
            size,
            role,
            highlight,
        });
        self
    }

    /// Splits the lines into pages, repeating a table's header whenever the
    /// table continues onto a new page.
    fn paginate(&self) -> Vec<Vec<Placed>> {
        let top = PAGE_HEIGHT - MARGIN;
        let floor = MARGIN + FOOTER_BAND;
        let mut pages: Vec<Vec<Placed>> = Vec::new();
        let mut current: Vec<Placed> = Vec::new();
        let mut sticky: Vec<Line> = Vec::new();
        let mut previous = Role::Body;
        let mut cursor = top;

        for line in &self.lines {
            match line.role {
                Role::TableHead => {
                    if previous != Role::TableHead {
                        sticky.clear();
                    }
                    sticky.push(line.clone());
                }
                Role::Body => sticky.clear(),
                Role::TableRow => {}
            }
            previous = line.role;

            if cursor - line.advance() < floor && !current.is_empty() {
                pages.push(std::mem::take(&mut current));
                cursor = top;
                if line.role == Role::TableRow {
                    for head in &sticky {
                        cursor -= head.advance();
                        current.push(Placed {
                            line: head.clone(),
                            baseline: cursor,
                        });
                    }
                }
            }
            cursor -= line.advance();
            current.push(Placed {
                line: line.clone(),
                baseline: cursor,
            });
        }

        if !current.is_empty() || pages.is_empty() {
            pages.push(current);
        }
        pages
    }
}

/// Draws one page's content stream.
fn draw(lines: &[Placed], page: usize, total: usize) -> Vec<u8> {
    let mut content = Content::new();
    for placed in lines {
        if placed.highlight() {
            // Behind the text, and colour state is restored before showing it.
            content
                .save_state()
                .set_fill_rgb(0.996, 0.882, 0.882)
                .rect(
                    MARGIN - 2.0,
                    placed.baseline - 0.25 * placed.line.size,
                    PAGE_WIDTH - 2.0 * MARGIN + 4.0,
                    placed.line.advance(),
                )
                .fill_nonzero()
                .restore_state();
        }
        if placed.line.text.is_empty() {
            continue;
        }
        content
            .begin_text()
            .set_font(Name(placed.line.face.resource()), placed.line.size)
            .next_line(MARGIN, placed.baseline)
            .show(Str(&encode(&placed.line.text)))
            .end_text();
    }

    let footer = format!("Page {page} of {total}");
    let width = footer.chars().count() as f32 * FOOTER_SIZE * CHAR_WIDTH_EM;
    content
        .begin_text()
        .set_font(Name(Face::Regular.resource()), FOOTER_SIZE)
        .next_line((PAGE_WIDTH - width) / 2.0, MARGIN)
        .show(Str(&encode(&footer)))
        .end_text();

    content.finish().to_vec()
}

impl Placed {
    fn highlight(&self) -> bool {
        self.line.highlight
    }
}

/// How many fixed-pitch characters fit between the margins at `size`.
fn columns_per_line(size: f32) -> usize {
    ((PAGE_WIDTH - 2.0 * MARGIN) / (size * CHAR_WIDTH_EM)) as usize
}

/// Column widths in characters: the widest value per column, shrunk
/// proportionally when the row would not fit between the margins.
fn column_widths(headers: &[String], rows: &[Vec<String>]) -> Vec<usize> {
    let mut widths: Vec<usize> = headers
        .iter()
        .map(|header| header.chars().count())
        .collect();
    for row in rows {
        for (index, cell) in row.iter().enumerate().take(widths.len()) {
            widths[index] = widths[index].max(cell.chars().count());
        }
    }
    let budget = columns_per_line(BODY_SIZE);
    if line_width(&widths) > budget {
        let gaps = COLUMN_GAP * (widths.len() - 1);
        let available = budget.saturating_sub(gaps);
        let total: usize = widths.iter().sum();
        for width in &mut widths {
            *width = (*width * available)
                .checked_div(total)
                .unwrap_or(MIN_COLUMN)
                .max(MIN_COLUMN);
        }
    }
    widths
}

fn line_width(widths: &[usize]) -> usize {
    widths.iter().sum::<usize>() + COLUMN_GAP * widths.len().saturating_sub(1)
}

/// Pads each cell to its column width, truncating anything wider.
fn format_row(cells: &[String], widths: &[usize]) -> String {
    let mut out = String::new();
    for (index, width) in widths.iter().enumerate() {
        if index > 0 {
            out.push_str(&" ".repeat(COLUMN_GAP));
        }
        let cell = cells.get(index).map_or("", String::as_str);
        let mut taken: String = cell.chars().take(*width).collect();
        let padding = width.saturating_sub(taken.chars().count());
        taken.push_str(&" ".repeat(padding));
        out.push_str(&taken);
    }
    out.trim_end().to_string()
}

/// Word wrap at `columns`, hard-splitting any word longer than a line.
fn wrap(text: &str, columns: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        let mut word = word;
        while word.chars().count() > columns {
            if !current.is_empty() {
                lines.push(std::mem::take(&mut current));
            }
            let split = word
                .char_indices()
                .nth(columns)
                .map_or(word.len(), |(offset, _)| offset);
            let (head, tail) = word.split_at(split);
            lines.push(head.to_string());
            word = tail;
        }
        let needed = word.chars().count() + usize::from(!current.is_empty());
        if current.chars().count() + needed > columns {
            lines.push(std::mem::take(&mut current));
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(word);
    }
    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }
    lines
}

/// WinAnsi bytes. A character outside the encoding becomes `?` - a report must
/// still render, and the HTML export keeps the full-fidelity text.
fn encode(text: &str) -> Vec<u8> {
    text.chars()
        .map(|ch| match ch as u32 {
            code @ (0x20..=0x7E | 0xA0..=0xFF) => code as u8,
            _ => b'?',
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers() -> Vec<String> {
        vec!["Hop".to_string(), "Operator".to_string()]
    }

    #[test]
    fn a_document_is_byte_identical_across_renders() {
        let build = || {
            let mut document = PdfDocument::new("t");
            document.heading("Heading");
            document.paragraph("body text");
            document.table(&headers(), &[vec!["1".into(), "AS64500".into()]], &[true]);
            document
        };
        assert_eq!(build().render(), build().render());
    }

    #[test]
    fn no_date_or_generated_identifier_reaches_the_file() {
        let bytes = PdfDocument::new("t").render();
        for marker in [
            &b"/CreationDate"[..],
            &b"/ModDate"[..],
            &b"/LastModified"[..],
        ] {
            assert!(
                !bytes.windows(marker.len()).any(|window| window == marker),
                "{} must not be written",
                String::from_utf8_lossy(marker)
            );
        }
        // The identifier is present but pinned, so it cannot vary per run.
        assert!(bytes
            .windows(5)
            .any(|window| window == b"/ID [" || window == b"/ID<0"));
    }

    #[test]
    fn a_standard_font_is_referenced_and_none_is_embedded() {
        let bytes = PdfDocument::new("t").render();
        let text = String::from_utf8_lossy(&bytes).to_string();
        assert!(text.contains("/BaseFont /Courier"));
        assert!(text.contains("/BaseFont /Courier-Bold"));
        assert!(
            !text.contains("/FontFile"),
            "a base-14 face must not embed font data"
        );
        assert!(bytes.starts_with(b"%PDF-1.7"));
        assert!(text.trim_end().ends_with("%%EOF"));
    }

    #[test]
    fn long_tables_break_across_pages_and_repeat_the_header() {
        let rows: Vec<Vec<String>> = (0..200)
            .map(|index| vec![index.to_string(), format!("AS{index}")])
            .collect();
        let mut document = PdfDocument::new("t");
        document.table(&headers(), &rows, &[]);
        let pages = document.paginate();
        assert!(pages.len() > 1, "200 rows cannot fit on one page");
        for (index, page) in pages.iter().enumerate() {
            assert!(
                page[0].line.text.starts_with("Hop"),
                "page {index} must start with the repeated column header"
            );
            assert!(page[1].line.text.starts_with("---"));
            for placed in page {
                assert!(
                    placed.baseline >= MARGIN,
                    "page {index} draws below the bottom margin"
                );
            }
        }
        let text = String::from_utf8_lossy(&document.render()).to_string();
        assert!(text.contains(&format!("Page 1 of {}", pages.len())));
    }

    #[test]
    fn an_empty_document_still_renders_one_page() {
        let bytes = PdfDocument::new("t").render();
        assert_eq!(PdfDocument::new("t").paginate().len(), 1);
        assert!(String::from_utf8_lossy(&bytes).contains("Page 1 of 1"));
    }

    #[test]
    fn wide_columns_are_shrunk_to_fit_the_page() {
        let wide = "x".repeat(400);
        let widths = column_widths(&headers(), &[vec![wide.clone(), wide]]);
        assert!(line_width(&widths) <= columns_per_line(BODY_SIZE));
        assert!(widths.iter().all(|width| *width >= MIN_COLUMN));
    }

    #[test]
    fn text_wraps_on_words_and_hard_splits_long_ones() {
        assert_eq!(wrap("a b c", 3), vec!["a b", "c"]);
        assert_eq!(wrap("abcdefg", 3), vec!["abc", "def", "g"]);
        assert_eq!(wrap("", 3), vec![""]);
    }

    #[test]
    fn unsupported_characters_become_question_marks() {
        assert_eq!(encode("ok"), b"ok");
        // Latin-1 survives, anything beyond WinAnsi does not.
        assert_eq!(encode("é"), vec![0xE9]);
        assert_eq!(encode("→\t"), b"??");
    }
}
