//! Deterministic PDF output for reports.
//!
//! [`PdfDocument`] is a small paginating block renderer built directly on
//! `pdf-writer` (MIT OR Apache-2.0, pure Rust, no C dependency and no font
//! file). It renders from a report's own model, exactly like the HTML path, so
//! the two outputs never drift apart.
//!
//! A document is a list of blocks (headings, paragraphs, a fact grid, cards,
//! tables, the path diagram). At render time each block is laid out into
//! pieces - the units a page break may fall between - and the pieces are
//! paginated: headings stay with what follows, cards and diagram parts are
//! never split, and a table repeats its header row on every page it spans.
//!
//! Three properties are deliberate:
//!
//! * **Deterministic.** Identical input produces byte-identical output. No
//!   creation or modification date is written, the file identifier is pinned to
//!   zeros, layout is plain `f32` arithmetic over the input, and every number
//!   written to a content stream is rounded to two decimals (colours to three),
//!   so a report can be diffed, checksummed or signed.
//! * **No embedded font.** Text uses the base-14 Helvetica, Helvetica-Bold and
//!   Courier faces every PDF reader ships built in; their advance widths come
//!   from [`super::metrics`], so wrapping and column widths are exact.
//! * **Uncompressed content streams**, so the text a report shows can be
//!   searched for in the raw bytes (the leak tests rely on this) and no
//!   compressor version can change the output.

use pdf_writer::{Content, Finish, Name, Pdf, Rect, Ref, Str, TextStr};

use super::diagram::{DiagramNode, NodeStyle, PathDiagram, Point, Segment, CONNECTOR_WIDTH, KAPPA};
use super::metrics::{encode, is_encodable, Face, ELLIPSIS};
use super::theme::{ReportPalette, ReportTheme, Rgb};

/// Footer note on every page of a document that had to replace characters
/// outside WinAnsi.
pub const REPLACED_NOTE: &str =
    "Some characters cannot be shown in a PDF and appear as ?. The HTML report shows them all.";

/// A4 in PDF points (1/72").
pub const PAGE_WIDTH: f32 = 595.0;
pub const PAGE_HEIGHT: f32 = 842.0;
pub const MARGIN: f32 = 48.0;
/// The width between the margins, which blocks span.
pub const CONTENT_WIDTH: f32 = PAGE_WIDTH - 2.0 * MARGIN;
/// Space reserved above the bottom margin for the page footer.
const FOOTER_BAND: f32 = 24.0;
/// The height blocks may fill on one page.
const BODY_HEIGHT: f32 = PAGE_HEIGHT - 2.0 * MARGIN - FOOTER_BAND;
const BODY_SIZE: f32 = 9.0;
const HEADING_SIZE: f32 = 15.0;
const SUBHEADING_SIZE: f32 = 11.0;
const FOOTER_SIZE: f32 = 8.0;
/// Baseline-to-baseline distance of running text as a multiple of its size.
const LINE_SPACING: f32 = 1.45;
/// Line height inside tables, cards and the fact grid.
const DENSE_SPACING: f32 = 1.35;
/// Space above a block that follows another one.
const BLOCK_GAP: f32 = 8.0;
const CELL_PAD_X: f32 = 4.0;
const CELL_PAD_Y: f32 = 2.5;
const MIN_COLUMN: f32 = 24.0;
const CARD_BAR: f32 = 3.0;
const CARD_PAD: f32 = 8.0;
const RULE_WIDTH: f32 = 0.5;
const BAND_PAD: f32 = 12.0;
const BAND_RADIUS: f32 = 6.0;
const BADGE_SIZE: f32 = 8.0;
const BADGE_HEIGHT: f32 = 14.0;
const BADGE_PAD_X: f32 = 7.0;
/// A header title longer than this many lines is cut with an ellipsis.
const TITLE_LINES: usize = 3;

/// A palette role, resolved against the document's palette when drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Tone {
    #[default]
    Text,
    Muted,
    Accent,
    Accent2,
    Success,
    Warning,
    Danger,
    Info,
}

impl Tone {
    pub fn color(self, palette: &ReportPalette) -> Rgb {
        match self {
            Tone::Text => palette.text,
            Tone::Muted => palette.text_muted,
            Tone::Accent => palette.accent,
            Tone::Accent2 => palette.accent2,
            Tone::Success => palette.success,
            Tone::Warning => palette.warning,
            Tone::Danger => palette.danger,
            Tone::Info => palette.info,
        }
    }
}

/// How a run of text is set.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextStyle {
    pub face: Face,
    pub size: f32,
    pub tone: Tone,
    /// Keep the block on the same page as the block after it.
    pub keep_with_next: bool,
}

impl TextStyle {
    pub const BODY: TextStyle = TextStyle {
        face: Face::Regular,
        size: BODY_SIZE,
        tone: Tone::Text,
        keep_with_next: false,
    };
    pub const HEADING: TextStyle = TextStyle {
        face: Face::Bold,
        size: HEADING_SIZE,
        tone: Tone::Text,
        keep_with_next: true,
    };
    pub const SUBHEADING: TextStyle = TextStyle {
        face: Face::Bold,
        size: SUBHEADING_SIZE,
        tone: Tone::Text,
        keep_with_next: true,
    };

    pub fn tone(self, tone: Tone) -> Self {
        Self { tone, ..self }
    }
}

/// One line of a [`Card`].
#[derive(Debug, Clone, PartialEq)]
pub struct CardLine {
    pub text: String,
    pub face: Face,
    pub tone: Tone,
    /// Set with a bullet and a hanging indent.
    pub bullet: bool,
}

impl CardLine {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            face: Face::Regular,
            tone: Tone::Text,
            bullet: false,
        }
    }

    pub fn bullet(text: impl Into<String>) -> Self {
        Self {
            bullet: true,
            ..Self::new(text)
        }
    }

    pub fn face(self, face: Face) -> Self {
        Self { face, ..self }
    }

    pub fn tone(self, tone: Tone) -> Self {
        Self { tone, ..self }
    }
}

/// A panel with a coloured bar down its left edge, kept on one page.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Card {
    pub bar: Tone,
    pub title: Option<String>,
    pub lines: Vec<CardLine>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Align {
    #[default]
    Left,
    Right,
}

/// A table column. Without a fixed width the column is sized to its content
/// and shares any shortfall with the other automatic columns.
#[derive(Debug, Clone, PartialEq)]
pub struct Column {
    pub header: String,
    pub align: Align,
    pub face: Face,
    pub width: Option<f32>,
}

impl Column {
    pub fn new(header: impl Into<String>) -> Self {
        Self {
            header: header.into(),
            align: Align::Left,
            face: Face::Regular,
            width: None,
        }
    }

    pub fn right(self) -> Self {
        Self {
            align: Align::Right,
            ..self
        }
    }

    pub fn face(self, face: Face) -> Self {
        Self { face, ..self }
    }

    pub fn width(self, points: f32) -> Self {
        Self {
            width: Some(points),
            ..self
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct TableCell {
    pub text: String,
    /// Text colour; the palette text colour when `None`.
    pub tone: Option<Tone>,
    /// Background, as a light tint of the tone.
    pub fill: Option<Tone>,
}

impl TableCell {
    pub fn tone(self, tone: Tone) -> Self {
        Self {
            tone: Some(tone),
            ..self
        }
    }

    pub fn fill(self, tone: Tone) -> Self {
        Self {
            fill: Some(tone),
            ..self
        }
    }
}

impl From<String> for TableCell {
    fn from(text: String) -> Self {
        Self {
            text,
            ..Self::default()
        }
    }
}

impl From<&str> for TableCell {
    fn from(text: &str) -> Self {
        text.to_string().into()
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct TableRow {
    pub cells: Vec<TableCell>,
    /// Emphasised with a danger tint across the whole row.
    pub highlight: bool,
}

impl TableRow {
    pub fn new(cells: impl IntoIterator<Item = impl Into<TableCell>>) -> Self {
        Self {
            cells: cells.into_iter().map(Into::into).collect(),
            highlight: false,
        }
    }

    pub fn highlighted(self, highlight: bool) -> Self {
        Self { highlight, ..self }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Table {
    pub columns: Vec<Column>,
    pub rows: Vec<TableRow>,
}

/// A document's opening band: a panel filled with the accent colour holding a
/// badge, a bold title and status lines. Kept on one page; text on the band is
/// black or white, whichever reads better on the accent.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Header {
    /// Short label in a rounded badge; omitted when empty.
    pub badge: String,
    /// Badge text colour; the badge itself is paper coloured.
    pub badge_tone: Tone,
    pub title: String,
    pub lines: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
enum Block {
    Header(Header),
    Text { text: String, style: TextStyle },
    Spacer(f32),
    Facts(Vec<(String, String)>),
    Card(Card),
    Table(Table),
    Diagram(Vec<DiagramNode>),
}

/// Where a page break may fall relative to a piece.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Flow,
    /// Repeated at the top of every page the table continues onto.
    TableHead,
    TableRow,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Stroke {
    color: Rgb,
    width: f32,
    dashed: bool,
}

/// One drawing operation, positioned relative to its piece's top edge (y
/// grows downward) with x measured from the page's left edge.
#[derive(Debug, Clone, PartialEq)]
enum Mark {
    Text {
        x: f32,
        baseline: f32,
        face: Face,
        size: f32,
        color: Rgb,
        text: String,
    },
    Fill {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        color: Rgb,
    },
    Shape {
        segments: Vec<Segment>,
        fill: Option<Rgb>,
        stroke: Option<Stroke>,
    },
}

/// An unbreakable unit of layout.
#[derive(Debug, Clone, PartialEq)]
struct Piece {
    height: f32,
    /// Dropped when the piece starts a page.
    space_before: f32,
    role: Role,
    keep_with_next: bool,
    marks: Vec<Mark>,
}

impl Piece {
    fn flow(height: f32, space_before: f32, marks: Vec<Mark>) -> Self {
        Self {
            height,
            space_before,
            role: Role::Flow,
            keep_with_next: false,
            marks,
        }
    }
}

/// A piece with its top resolved on a page, below the top margin.
#[derive(Debug, Clone, PartialEq)]
struct Placed<'a> {
    piece: &'a Piece,
    top: f32,
}

/// A paginating PDF document built from blocks.
#[derive(Debug, Clone, PartialEq)]
pub struct PdfDocument {
    title: String,
    palette: ReportPalette,
    blocks: Vec<Block>,
    footer: Option<String>,
}

impl Default for PdfDocument {
    fn default() -> Self {
        Self::new("")
    }
}

impl PdfDocument {
    /// A new document in the default theme's print colours; `title` is
    /// document metadata, not a printed line.
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            palette: *ReportTheme::default().print_safe().colors(),
            blocks: Vec::new(),
            footer: None,
        }
    }

    /// Text set at the left of every page footer, with the page number moved
    /// to the right.
    pub fn with_footer(mut self, text: impl Into<String>) -> Self {
        self.footer = Some(text.into());
        self
    }

    /// The opening band.
    pub fn header(&mut self, header: Header) -> &mut Self {
        self.blocks.push(Block::Header(header));
        self
    }

    /// Draws with `theme`'s print-safe colours: the PDF is always light paper.
    pub fn with_theme(mut self, theme: &ReportTheme) -> Self {
        self.palette = *theme.print_safe().colors();
        self
    }

    pub fn palette(&self) -> &ReportPalette {
        &self.palette
    }

    /// A bold heading, wrapped to the page width.
    pub fn heading(&mut self, text: &str) -> &mut Self {
        self.text(text, TextStyle::HEADING)
    }

    /// A section title, kept with the block after it.
    pub fn subheading(&mut self, text: &str) -> &mut Self {
        self.text(text, TextStyle::SUBHEADING)
    }

    /// Body text, wrapped to the page width.
    pub fn paragraph(&mut self, text: &str) -> &mut Self {
        self.text(text, TextStyle::BODY)
    }

    /// Text in any style, wrapped to the page width.
    pub fn text(&mut self, text: &str, style: TextStyle) -> &mut Self {
        self.blocks.push(Block::Text {
            text: text.to_string(),
            style,
        });
        self
    }

    /// One body line of vertical space (dropped at the top of a page).
    pub fn blank(&mut self) -> &mut Self {
        self.blocks.push(Block::Spacer(BODY_SIZE * LINE_SPACING));
        self
    }

    /// A two-column label and value grid; values wrap.
    pub fn facts(&mut self, facts: &[(String, String)]) -> &mut Self {
        self.blocks.push(Block::Facts(facts.to_vec()));
        self
    }

    pub fn card(&mut self, card: Card) -> &mut Self {
        self.blocks.push(Block::Card(card));
        self
    }

    /// A plain table with automatic columns. `highlighted` emphasises rows by
    /// index; a missing entry is not highlighted.
    pub fn table(
        &mut self,
        headers: &[String],
        rows: &[Vec<String>],
        highlighted: &[bool],
    ) -> &mut Self {
        let table = Table {
            columns: headers.iter().map(Column::new).collect(),
            rows: rows
                .iter()
                .enumerate()
                .map(|(index, row)| {
                    TableRow::new(row.iter().map(String::as_str))
                        .highlighted(highlighted.get(index).copied().unwrap_or(false))
                })
                .collect(),
        };
        self.table_with(table)
    }

    /// A table whose header row repeats on every page it spans.
    pub fn table_with(&mut self, table: Table) -> &mut Self {
        if !table.columns.is_empty() {
            self.blocks.push(Block::Table(table));
        }
        self
    }

    /// The path diagram across the content width; a path too long for one
    /// page continues on the next.
    pub fn diagram(&mut self, nodes: &[DiagramNode]) -> &mut Self {
        self.blocks.push(Block::Diagram(nodes.to_vec()));
        self
    }

    /// The finished PDF bytes. Identical input gives identical bytes.
    pub fn render(&self) -> Vec<u8> {
        let pieces = self.pieces();
        let pages = paginate(&pieces);
        let replaced = pieces
            .iter()
            .flat_map(|piece| &piece.marks)
            .any(|mark| matches!(mark, Mark::Text { text, .. } if !is_encodable(text)))
            || self
                .footer
                .as_deref()
                .is_some_and(|text| !is_encodable(text));
        let mut pdf = Pdf::new();
        // Pinned rather than derived from the clock or a random source: the
        // trailer is the usual place a PDF stops being reproducible.
        pdf.set_file_id((vec![0; 16], vec![0; 16]));

        let catalog_id = Ref::new(1);
        let page_tree_id = Ref::new(2);
        let info_id = Ref::new(3);
        let font_ids: Vec<(Face, Ref)> = Face::ALL
            .iter()
            .enumerate()
            .map(|(index, face)| (*face, Ref::new(4 + index as i32)))
            .collect();
        let first_page = 4 + Face::ALL.len() as i32;
        // Each page owns two ids: the page dictionary and its content stream.
        let page_ids: Vec<Ref> = (0..pages.len())
            .map(|index| Ref::new(first_page + 2 * index as i32))
            .collect();

        pdf.catalog(catalog_id).pages(page_tree_id);
        // Title only - `/CreationDate` and `/ModDate` are exactly what would
        // make two renders of the same report differ.
        pdf.document_info(info_id).title(TextStr(&self.title));
        pdf.pages(page_tree_id)
            .kids(page_ids.iter().copied())
            .count(page_ids.len() as i32);
        for (face, id) in &font_ids {
            pdf.type1_font(*id)
                .base_font(Name(face.base_font().as_bytes()))
                .encoding_predefined(Name(b"WinAnsiEncoding"));
        }

        for (index, placed) in pages.iter().enumerate() {
            let page_id = page_ids[index];
            let content_id = Ref::new(page_id.get() + 1);
            let mut page = pdf.page(page_id);
            page.parent(page_tree_id)
                .media_box(Rect::new(0.0, 0.0, PAGE_WIDTH, PAGE_HEIGHT))
                .contents(content_id);
            let mut resources = page.resources();
            let mut fonts = resources.fonts();
            for (face, id) in &font_ids {
                fonts.pair(Name(face.resource().as_bytes()), *id);
            }
            fonts.finish();
            resources.finish();
            page.finish();
            let content = self.draw(placed, index + 1, pages.len(), replaced);
            pdf.stream(content_id, &content);
        }

        pdf.finish()
    }

    /// Lays every block out into pieces.
    fn pieces(&self) -> Vec<Piece> {
        let mut pieces = Vec::new();
        for (index, block) in self.blocks.iter().enumerate() {
            let gap = if index == 0 { 0.0 } else { BLOCK_GAP };
            match block {
                Block::Header(header) => header_pieces(&mut pieces, header, gap, &self.palette),
                Block::Text { text, style } => {
                    text_pieces(&mut pieces, text, *style, gap, &self.palette)
                }
                Block::Spacer(height) => pieces.push(Piece::flow(0.0, *height, Vec::new())),
                Block::Facts(facts) => fact_pieces(&mut pieces, facts, gap, &self.palette),
                Block::Card(card) => card_pieces(&mut pieces, card, gap, &self.palette),
                Block::Table(table) => table_pieces(&mut pieces, table, gap, &self.palette),
                Block::Diagram(nodes) => diagram_pieces(&mut pieces, nodes, gap, &self.palette),
            }
        }
        pieces
    }

    /// Draws one page's content stream.
    fn draw(&self, placed: &[Placed], page: usize, total: usize, replaced: bool) -> Vec<u8> {
        let mut content = Content::new();
        for item in placed {
            for mark in &item.piece.marks {
                draw_mark(&mut content, mark, MARGIN + item.top);
            }
        }
        let muted = self.palette.text_muted;
        let number = format!("Page {page} of {total}");
        let width = Face::Regular.text_width(FOOTER_SIZE, &number);
        let number_x = match &self.footer {
            Some(footer) => {
                let room = CONTENT_WIDTH - width - 2.0 * CELL_PAD_X;
                let text = Face::Regular.truncate(FOOTER_SIZE, footer, room);
                draw_text(
                    &mut content,
                    MARGIN,
                    MARGIN,
                    Face::Regular,
                    FOOTER_SIZE,
                    muted,
                    &text,
                );
                PAGE_WIDTH - MARGIN - width
            }
            None => (PAGE_WIDTH - width) / 2.0,
        };
        draw_text(
            &mut content,
            number_x,
            MARGIN,
            Face::Regular,
            FOOTER_SIZE,
            muted,
            &number,
        );
        if replaced {
            // Above the footer line, still inside the band reserved for it.
            draw_text(
                &mut content,
                MARGIN,
                MARGIN + FOOTER_SIZE * DENSE_SPACING,
                Face::Italic,
                FOOTER_SIZE,
                muted,
                REPLACED_NOTE,
            );
        }
        content.finish().to_vec()
    }

    /// The page-space baseline and text of every drawn body line, per page.
    #[cfg(test)]
    pub(super) fn text_lines(&self) -> Vec<Vec<(f32, String)>> {
        let pieces = self.pieces();
        paginate(&pieces)
            .iter()
            .map(|page| {
                page.iter()
                    .flat_map(|placed| {
                        placed
                            .piece
                            .marks
                            .iter()
                            .filter_map(move |mark| match mark {
                                Mark::Text { baseline, text, .. } => Some((
                                    PAGE_HEIGHT - MARGIN - placed.top - baseline,
                                    text.clone(),
                                )),
                                _ => None,
                            })
                    })
                    .collect()
            })
            .collect()
    }
}

fn header_pieces(pieces: &mut Vec<Piece>, header: &Header, gap: f32, palette: &ReportPalette) {
    let band = palette.accent;
    let ink = band.ink();
    let inner_x = MARGIN + BAND_PAD;
    let inner_width = CONTENT_WIDTH - 2.0 * BAND_PAD;
    let mut marks = Vec::new();
    let mut y = BAND_PAD;

    if !header.badge.is_empty() {
        let text = Face::Bold.truncate(BADGE_SIZE, &header.badge, inner_width - 2.0 * BADGE_PAD_X);
        let width = Face::Bold.text_width(BADGE_SIZE, &text) + 2.0 * BADGE_PAD_X;
        marks.push(Mark::Shape {
            segments: rounded_rect(inner_x, y, width, BADGE_HEIGHT, BADGE_HEIGHT / 2.0),
            fill: Some(palette.base),
            stroke: None,
        });
        marks.push(Mark::Text {
            x: inner_x + BADGE_PAD_X,
            baseline: baseline_in(y, BADGE_HEIGHT, BADGE_SIZE),
            face: Face::Bold,
            size: BADGE_SIZE,
            color: header.badge_tone.color(palette),
            text,
        });
        y += BADGE_HEIGHT + 6.0;
    }

    let title_height = HEADING_SIZE * 1.25;
    let mut titles = wrap(&header.title, Face::Bold, HEADING_SIZE, inner_width);
    if titles.len() > TITLE_LINES {
        titles.truncate(TITLE_LINES);
        if let Some(last) = titles.last_mut() {
            let room = inner_width - Face::Bold.text_width(HEADING_SIZE, ELLIPSIS);
            let cut = Face::Bold.truncate(HEADING_SIZE, last, room);
            *last = format!("{}{ELLIPSIS}", cut.trim_end_matches(ELLIPSIS));
        }
    }
    for text in titles {
        marks.push(Mark::Text {
            x: inner_x,
            baseline: baseline_in(y, title_height, HEADING_SIZE),
            face: Face::Bold,
            size: HEADING_SIZE,
            color: ink,
            text,
        });
        y += title_height;
    }

    let line_height = BODY_SIZE * LINE_SPACING;
    for line in &header.lines {
        for text in wrap(line, Face::Regular, BODY_SIZE, inner_width) {
            marks.push(Mark::Text {
                x: inner_x,
                baseline: baseline_in(y, line_height, BODY_SIZE),
                face: Face::Regular,
                size: BODY_SIZE,
                color: ink,
                text,
            });
            y += line_height;
        }
    }
    let height = y + BAND_PAD;
    marks.insert(
        0,
        Mark::Shape {
            segments: rounded_rect(MARGIN, 0.0, CONTENT_WIDTH, height, BAND_RADIUS),
            fill: Some(band),
            stroke: None,
        },
    );
    pieces.push(Piece::flow(height, gap, marks));
}

/// A closed rectangle path with corners rounded by quarter-circle Beziers.
fn rounded_rect(x: f32, y: f32, width: f32, height: f32, radius: f32) -> Vec<Segment> {
    let r = radius.min(width / 2.0).min(height / 2.0);
    let k = r * KAPPA;
    let (right, bottom) = (x + width, y + height);
    vec![
        Segment::MoveTo(Point::new(x + r, y)),
        Segment::LineTo(Point::new(right - r, y)),
        Segment::CubicTo(
            Point::new(right - r + k, y),
            Point::new(right, y + r - k),
            Point::new(right, y + r),
        ),
        Segment::LineTo(Point::new(right, bottom - r)),
        Segment::CubicTo(
            Point::new(right, bottom - r + k),
            Point::new(right - r + k, bottom),
            Point::new(right - r, bottom),
        ),
        Segment::LineTo(Point::new(x + r, bottom)),
        Segment::CubicTo(
            Point::new(x + r - k, bottom),
            Point::new(x, bottom - r + k),
            Point::new(x, bottom - r),
        ),
        Segment::LineTo(Point::new(x, y + r)),
        Segment::CubicTo(
            Point::new(x, y + r - k),
            Point::new(x + r - k, y),
            Point::new(x + r, y),
        ),
    ]
}

/// Splits pieces into pages, repeating a table's header whenever the table
/// continues onto a new page.
fn paginate(pieces: &[Piece]) -> Vec<Vec<Placed<'_>>> {
    let mut pages: Vec<Vec<Placed>> = Vec::new();
    let mut current: Vec<Placed> = Vec::new();
    let mut sticky: Option<&Piece> = None;
    let mut cursor = 0.0;

    for (index, piece) in pieces.iter().enumerate() {
        match piece.role {
            Role::TableHead => sticky = Some(piece),
            Role::Flow => sticky = None,
            Role::TableRow => {}
        }
        let mut gap = if current.is_empty() {
            0.0
        } else {
            piece.space_before
        };
        let mut needed = gap + piece.height;
        if piece.keep_with_next {
            if let Some(next) = pieces.get(index + 1) {
                needed += next.space_before + next.height;
            }
        }
        if cursor + needed > BODY_HEIGHT && !current.is_empty() {
            pages.push(std::mem::take(&mut current));
            cursor = 0.0;
            gap = 0.0;
            if piece.role == Role::TableRow {
                if let Some(head) = sticky {
                    current.push(Placed {
                        piece: head,
                        top: cursor,
                    });
                    cursor += head.height;
                }
            }
        }
        cursor += gap;
        current.push(Placed { piece, top: cursor });
        cursor += piece.height;
    }

    if !current.is_empty() || pages.is_empty() {
        pages.push(current);
    }
    pages
}

/// Baseline of a line of text set in a box `line_height` tall at `top`,
/// centring the cap height in the box.
fn baseline_in(top: f32, line_height: f32, size: f32) -> f32 {
    top + (line_height + size * 0.7) / 2.0
}

fn text_pieces(
    pieces: &mut Vec<Piece>,
    text: &str,
    style: TextStyle,
    gap: f32,
    palette: &ReportPalette,
) {
    let line_height = style.size * LINE_SPACING;
    let lines = wrap(text, style.face, style.size, CONTENT_WIDTH);
    let last = lines.len() - 1;
    for (index, line) in lines.into_iter().enumerate() {
        let marks = if line.is_empty() {
            Vec::new()
        } else {
            vec![Mark::Text {
                x: MARGIN,
                baseline: baseline_in(0.0, line_height, style.size),
                face: style.face,
                size: style.size,
                color: style.tone.color(palette),
                text: line,
            }]
        };
        let mut piece = Piece::flow(line_height, if index == 0 { gap } else { 0.0 }, marks);
        // Lines of a kept block hold together and to whatever follows.
        piece.keep_with_next = style.keep_with_next || (index < last && last < 3);
        pieces.push(piece);
    }
}

fn fact_pieces(
    pieces: &mut Vec<Piece>,
    facts: &[(String, String)],
    gap: f32,
    palette: &ReportPalette,
) {
    let size = BODY_SIZE;
    let line_height = size * DENSE_SPACING;
    let label_width = facts
        .iter()
        .map(|(label, _)| Face::Bold.text_width(size, label))
        .fold(0.0, f32::max)
        .min(CONTENT_WIDTH * 0.4);
    let value_x = MARGIN + label_width + 12.0;
    let value_width = MARGIN + CONTENT_WIDTH - value_x;
    for (index, (label, value)) in facts.iter().enumerate() {
        let labels = wrap(label, Face::Bold, size, label_width);
        let values = wrap(value, Face::Regular, size, value_width);
        let mut marks = Vec::new();
        for (line, text) in labels.iter().enumerate() {
            marks.push(text_mark(
                MARGIN,
                line,
                line_height,
                Face::Bold,
                size,
                palette.text_muted,
                text,
            ));
        }
        for (line, text) in values.iter().enumerate() {
            marks.push(text_mark(
                value_x,
                line,
                line_height,
                Face::Regular,
                size,
                palette.text,
                text,
            ));
        }
        let lines = labels.len().max(values.len());
        pieces.push(Piece::flow(
            lines as f32 * line_height,
            if index == 0 { gap } else { 0.0 },
            marks,
        ));
    }
}

/// A text mark on line `line` of a block of `line_height` lines.
fn text_mark(
    x: f32,
    line: usize,
    line_height: f32,
    face: Face,
    size: f32,
    color: Rgb,
    text: &str,
) -> Mark {
    Mark::Text {
        x,
        baseline: baseline_in(line as f32 * line_height, line_height, size),
        face,
        size,
        color,
        text: text.to_string(),
    }
}

fn card_pieces(pieces: &mut Vec<Piece>, card: &Card, gap: f32, palette: &ReportPalette) {
    let size = BODY_SIZE;
    let line_height = size * DENSE_SPACING;
    let inner_x = MARGIN + CARD_BAR + CARD_PAD;
    let inner_width = CONTENT_WIDTH - CARD_BAR - 2.0 * CARD_PAD;
    let bullet = "\u{2022} ";
    let indent = Face::Regular.text_width(size, bullet);

    // The marks of each laid-out line, positioned within that line.
    let line_mark = |x: f32, face: Face, size: f32, color: Rgb, text: String| Mark::Text {
        x,
        baseline: baseline_in(0.0, line_height, size),
        face,
        size,
        color,
        text,
    };
    let mut rows: Vec<Vec<Mark>> = Vec::new();
    if let Some(title) = &card.title {
        let title_size = SUBHEADING_SIZE - 1.0;
        for text in wrap(title, Face::Bold, title_size, inner_width) {
            rows.push(vec![line_mark(
                inner_x,
                Face::Bold,
                title_size,
                palette.text,
                text,
            )]);
        }
    }
    for line in &card.lines {
        let color = line.tone.color(palette);
        let (x, width) = if line.bullet {
            (inner_x + indent, inner_width - indent)
        } else {
            (inner_x, inner_width)
        };
        for (index, text) in wrap(&line.text, line.face, size, width)
            .into_iter()
            .enumerate()
        {
            let mut row = vec![line_mark(x, line.face, size, color, text)];
            if line.bullet && index == 0 {
                row.push(line_mark(
                    inner_x,
                    Face::Regular,
                    size,
                    color,
                    bullet.trim_end().to_string(),
                ));
            }
            rows.push(row);
        }
    }

    let total = rows.len() as f32 * line_height + 2.0 * CARD_PAD;
    let background = |y: f32, height: f32| {
        vec![
            Mark::Fill {
                x: MARGIN,
                y,
                width: CONTENT_WIDTH,
                height,
                color: palette.panel,
            },
            Mark::Fill {
                x: MARGIN,
                y,
                width: CARD_BAR,
                height,
                color: card.bar.color(palette),
            },
        ]
    };
    if total <= BODY_HEIGHT {
        let mut marks = background(0.0, total);
        for (index, row) in rows.into_iter().enumerate() {
            let top = CARD_PAD + index as f32 * line_height;
            marks.extend(row.into_iter().map(|mark| shift(mark, top)));
        }
        pieces.push(Piece::flow(total, gap, marks));
        return;
    }
    // Taller than a page: split between lines, each line carrying its slice
    // of the panel.
    let count = rows.len();
    for (index, row) in rows.into_iter().enumerate() {
        let top_pad = if index == 0 { CARD_PAD } else { 0.0 };
        let bottom_pad = if index + 1 == count { CARD_PAD } else { 0.0 };
        let height = top_pad + line_height + bottom_pad;
        let mut marks = background(0.0, height);
        marks.extend(row.into_iter().map(|mark| shift(mark, top_pad)));
        pieces.push(Piece::flow(
            height,
            if index == 0 { gap } else { 0.0 },
            marks,
        ));
    }
}

/// Moves a mark down by `dy`.
fn shift(mark: Mark, dy: f32) -> Mark {
    match mark {
        Mark::Text {
            x,
            baseline,
            face,
            size,
            color,
            text,
        } => Mark::Text {
            x,
            baseline: baseline + dy,
            face,
            size,
            color,
            text,
        },
        Mark::Fill {
            x,
            y,
            width,
            height,
            color,
        } => Mark::Fill {
            x,
            y: y + dy,
            width,
            height,
            color,
        },
        Mark::Shape {
            segments,
            fill,
            stroke,
        } => Mark::Shape {
            segments: segments
                .into_iter()
                .map(|segment| offset_segment(segment, 0.0, dy))
                .collect(),
            fill,
            stroke,
        },
    }
}

fn offset_segment(segment: Segment, dx: f32, dy: f32) -> Segment {
    let at = |p: Point| Point::new(p.x + dx, p.y + dy);
    match segment {
        Segment::MoveTo(p) => Segment::MoveTo(at(p)),
        Segment::LineTo(p) => Segment::LineTo(at(p)),
        Segment::CubicTo(a, b, p) => Segment::CubicTo(at(a), at(b), at(p)),
    }
}

/// Column widths in points: fixed columns as given; automatic columns at
/// their natural width when everything fits, otherwise the widest are capped
/// first so short numeric columns stay intact and long text wraps.
fn column_widths(table: &Table) -> Vec<f32> {
    let natural: Vec<f32> = table
        .columns
        .iter()
        .enumerate()
        .map(|(index, column)| {
            let header = Face::Bold.text_width(BODY_SIZE, &column.header);
            let widest = table
                .rows
                .iter()
                .filter_map(|row| row.cells.get(index))
                .map(|cell| column.face.text_width(BODY_SIZE, &cell.text))
                .fold(header, f32::max);
            widest + 2.0 * CELL_PAD_X
        })
        .collect();
    let fixed: f32 = table.columns.iter().filter_map(|column| column.width).sum();
    let auto: Vec<usize> = (0..table.columns.len())
        .filter(|index| table.columns[*index].width.is_none())
        .collect();
    let available = (CONTENT_WIDTH - fixed).max(0.0);
    let wanted: f32 = auto.iter().map(|index| natural[*index]).sum();

    let cap = if wanted <= available {
        f32::INFINITY
    } else {
        // The largest cap where capped columns plus the uncapped ones fit.
        let mut sorted: Vec<f32> = auto.iter().map(|index| natural[*index]).collect();
        sorted.sort_by(f32::total_cmp);
        let mut remaining = available;
        let mut cap = 0.0;
        for (taken, width) in sorted.iter().enumerate() {
            let share = remaining / (sorted.len() - taken) as f32;
            if *width > share {
                cap = share;
                break;
            }
            remaining -= width;
        }
        cap
    };
    let mut widths: Vec<f32> = table
        .columns
        .iter()
        .enumerate()
        .map(|(index, column)| {
            column
                .width
                .unwrap_or_else(|| natural[index].min(cap).max(MIN_COLUMN))
        })
        .collect();
    // Spread leftover room over the automatic columns so the table spans the
    // content width.
    let total: f32 = widths.iter().sum();
    let auto_total: f32 = auto.iter().map(|index| widths[*index]).sum();
    if total < CONTENT_WIDTH && auto_total > 0.0 {
        let spare = CONTENT_WIDTH - total;
        for index in &auto {
            widths[*index] += spare * widths[*index] / auto_total;
        }
    }
    widths
}

fn table_pieces(pieces: &mut Vec<Piece>, table: &Table, gap: f32, palette: &ReportPalette) {
    let size = BODY_SIZE;
    let line_height = size * DENSE_SPACING;
    let widths = column_widths(table);
    let lefts: Vec<f32> = widths
        .iter()
        .scan(MARGIN, |x, width| {
            let left = *x;
            *x += width;
            Some(left)
        })
        .collect();
    let row_width: f32 = widths.iter().sum();

    // Each column's lines for one row's texts.
    let layout_row = |texts: Vec<(&str, Face)>| -> Vec<Vec<String>> {
        texts
            .into_iter()
            .zip(&widths)
            .map(|((text, face), width)| wrap(text, face, size, width - 2.0 * CELL_PAD_X))
            .collect()
    };
    let cell_x = |index: usize, face: Face, text: &str| match table.columns[index].align {
        Align::Left => lefts[index] + CELL_PAD_X,
        Align::Right => lefts[index] + widths[index] - CELL_PAD_X - face.text_width(size, text),
    };
    let rule = |y: f32, width: f32| Mark::Shape {
        segments: vec![
            Segment::MoveTo(Point::new(MARGIN, y)),
            Segment::LineTo(Point::new(MARGIN + row_width, y)),
        ],
        fill: None,
        stroke: Some(Stroke {
            color: palette.border,
            width,
            dashed: false,
        }),
    };

    let headers = layout_row(
        table
            .columns
            .iter()
            .map(|column| (column.header.as_str(), Face::Bold))
            .collect(),
    );
    let head_lines = headers.iter().map(Vec::len).max().unwrap_or(1);
    let head_height = head_lines as f32 * line_height + 2.0 * CELL_PAD_Y;
    let mut head_marks = vec![Mark::Fill {
        x: MARGIN,
        y: 0.0,
        width: row_width,
        height: head_height,
        color: palette.panel,
    }];
    for (index, lines) in headers.iter().enumerate() {
        for (line, text) in lines.iter().enumerate() {
            head_marks.push(shift(
                text_mark(
                    cell_x(index, Face::Bold, text),
                    line,
                    line_height,
                    Face::Bold,
                    size,
                    palette.text,
                    text,
                ),
                CELL_PAD_Y,
            ));
        }
    }
    head_marks.push(rule(head_height, 2.0 * RULE_WIDTH));
    pieces.push(Piece {
        height: head_height,
        space_before: gap,
        role: Role::TableHead,
        keep_with_next: true,
        marks: head_marks,
    });

    // Rows taller than a page (after the repeated header) split by lines.
    let max_lines =
        (((BODY_HEIGHT - head_height - 2.0 * CELL_PAD_Y) / line_height).floor() as usize).max(1);
    for row in &table.rows {
        let texts = (0..table.columns.len())
            .map(|index| {
                let text = row.cells.get(index).map_or("", |cell| cell.text.as_str());
                (text, table.columns[index].face)
            })
            .collect();
        let cells = layout_row(texts);
        let lines = cells.iter().map(Vec::len).max().unwrap_or(1);
        let mut start = 0;
        while start < lines {
            let end = (start + max_lines).min(lines);
            let height = (end - start) as f32 * line_height + 2.0 * CELL_PAD_Y;
            let mut marks = Vec::new();
            if row.highlight {
                marks.push(Mark::Fill {
                    x: MARGIN,
                    y: 0.0,
                    width: row_width,
                    height,
                    color: palette.tint(palette.danger),
                });
            }
            for (index, cell_lines) in cells.iter().enumerate() {
                let cell = row.cells.get(index);
                if let Some(fill) = cell.and_then(|cell| cell.fill) {
                    marks.push(Mark::Fill {
                        x: lefts[index],
                        y: 0.0,
                        width: widths[index],
                        height,
                        color: palette.tint(fill.color(palette)),
                    });
                }
                let face = table.columns[index].face;
                let color = cell
                    .and_then(|cell| cell.tone)
                    .unwrap_or_default()
                    .color(palette);
                for (line, text) in cell_lines.iter().enumerate().take(end).skip(start) {
                    if text.is_empty() {
                        continue;
                    }
                    marks.push(shift(
                        text_mark(
                            cell_x(index, face, text),
                            line - start,
                            line_height,
                            face,
                            size,
                            color,
                            text,
                        ),
                        CELL_PAD_Y,
                    ));
                }
            }
            marks.push(rule(height, RULE_WIDTH));
            pieces.push(Piece {
                height,
                space_before: 0.0,
                role: Role::TableRow,
                keep_with_next: false,
                marks,
            });
            start = end;
        }
    }
}

fn diagram_pieces(
    pieces: &mut Vec<Piece>,
    nodes: &[DiagramNode],
    gap: f32,
    palette: &ReportPalette,
) {
    let parts = PathDiagram::layout_parts(nodes, CONTENT_WIDTH, BODY_HEIGHT);
    for (index, part) in parts.iter().enumerate() {
        let x0 = MARGIN + (CONTENT_WIDTH - part.width) / 2.0;
        let mut marks = Vec::new();
        for connector in &part.connectors {
            marks.push(Mark::Shape {
                segments: connector
                    .segments
                    .iter()
                    .map(|segment| offset_segment(*segment, x0, 0.0))
                    .collect(),
                fill: None,
                stroke: Some(Stroke {
                    color: palette.text_muted,
                    width: CONNECTOR_WIDTH,
                    dashed: false,
                }),
            });
        }
        for node in &part.nodes {
            let style = NodeStyle::of(node.state, palette);
            marks.push(Mark::Shape {
                segments: circle(Point::new(node.center.x + x0, node.center.y), node.radius),
                fill: Some(style.fill),
                stroke: Some(Stroke {
                    color: style.stroke,
                    width: style.stroke_width,
                    dashed: style.dashed,
                }),
            });
            let ttl = node.ttl_label();
            marks.push(Mark::Text {
                x: ttl.left() + x0,
                baseline: ttl.baseline.y,
                face: ttl.face,
                size: ttl.size,
                color: palette.text,
                text: ttl.text,
            });
        }
        for label in &part.labels {
            let color = match label.kind {
                super::diagram::LabelKind::Operator => palette.text,
                super::diagram::LabelKind::Address => palette.text_muted,
            };
            marks.push(Mark::Text {
                x: label.text.left() + x0,
                baseline: label.text.baseline.y,
                face: label.text.face,
                size: label.text.size,
                color,
                text: label.text.text.clone(),
            });
        }
        pieces.push(Piece::flow(
            part.height,
            if index == 0 { gap } else { 0.0 },
            marks,
        ));
    }
}

/// A closed circle path of four quarter-circle Beziers.
fn circle(center: Point, radius: f32) -> Vec<Segment> {
    let k = radius * KAPPA;
    let (cx, cy, r) = (center.x, center.y, radius);
    vec![
        Segment::MoveTo(Point::new(cx + r, cy)),
        Segment::CubicTo(
            Point::new(cx + r, cy + k),
            Point::new(cx + k, cy + r),
            Point::new(cx, cy + r),
        ),
        Segment::CubicTo(
            Point::new(cx - k, cy + r),
            Point::new(cx - r, cy + k),
            Point::new(cx - r, cy),
        ),
        Segment::CubicTo(
            Point::new(cx - r, cy - k),
            Point::new(cx - k, cy - r),
            Point::new(cx, cy - r),
        ),
        Segment::CubicTo(
            Point::new(cx + k, cy - r),
            Point::new(cx + r, cy - k),
            Point::new(cx + r, cy),
        ),
    ]
}

/// Two decimals: the fixed precision every coordinate is written with.
fn q(value: f32) -> f32 {
    let rounded = (value * 100.0).round() / 100.0;
    if rounded == 0.0 {
        0.0
    } else {
        rounded
    }
}

fn set_fill(content: &mut Content, color: Rgb) {
    let [r, g, b] = color.pdf();
    content.set_fill_rgb(r, g, b);
}

fn draw_text(
    content: &mut Content,
    x: f32,
    baseline: f32,
    face: Face,
    size: f32,
    color: Rgb,
    text: &str,
) {
    set_fill(content, color);
    content
        .begin_text()
        .set_font(Name(face.resource().as_bytes()), q(size))
        .next_line(q(x), q(baseline))
        .show(Str(&encode(text)))
        .end_text();
}

/// Draws a mark whose piece starts `top` points below the page's top edge.
fn draw_mark(content: &mut Content, mark: &Mark, top: f32) {
    let y = |offset: f32| PAGE_HEIGHT - top - offset;
    match mark {
        Mark::Text {
            x,
            baseline,
            face,
            size,
            color,
            text,
        } => {
            if !text.is_empty() {
                draw_text(content, *x, y(*baseline), *face, *size, *color, text);
            }
        }
        Mark::Fill {
            x,
            y: offset,
            width,
            height,
            color,
        } => {
            set_fill(content, *color);
            content
                .rect(q(*x), q(y(offset + height)), q(*width), q(*height))
                .fill_nonzero();
        }
        Mark::Shape {
            segments,
            fill,
            stroke,
        } => {
            content.save_state();
            if let Some(color) = fill {
                set_fill(content, *color);
            }
            if let Some(stroke) = stroke {
                let [r, g, b] = stroke.color.pdf();
                content
                    .set_stroke_rgb(r, g, b)
                    .set_line_width(q(stroke.width));
                if stroke.dashed {
                    content.set_dash_pattern([3.0, 2.0], 0.0);
                }
            }
            for segment in segments {
                match *segment {
                    Segment::MoveTo(p) => content.move_to(q(p.x), q(y(p.y))),
                    Segment::LineTo(p) => content.line_to(q(p.x), q(y(p.y))),
                    Segment::CubicTo(a, b, p) => {
                        content.cubic_to(q(a.x), q(y(a.y)), q(b.x), q(y(b.y)), q(p.x), q(y(p.y)))
                    }
                };
            }
            match (fill.is_some(), stroke.is_some()) {
                (true, true) => content.fill_nonzero_and_stroke(),
                (true, false) => content.fill_nonzero(),
                _ => content.stroke(),
            };
            content.restore_state();
        }
    }
}

/// Word wrap at `max_width` points, hard-splitting any word longer than a
/// line. Always returns at least one (possibly empty) line.
fn wrap(text: &str, face: Face, size: f32, max_width: f32) -> Vec<String> {
    let space = face.text_width(size, " ");
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut current_width = 0.0;
    for word in text.split_whitespace() {
        let mut word = word.to_string();
        let mut word_width = face.text_width(size, &word);
        while word_width > max_width {
            if !current.is_empty() {
                lines.push(std::mem::take(&mut current));
                current_width = 0.0;
            }
            let mut head = String::new();
            let mut head_width = 0.0;
            for ch in word.chars() {
                let width = face.text_width(size, ch.encode_utf8(&mut [0; 4]));
                if head_width + width > max_width && !head.is_empty() {
                    break;
                }
                head_width += width;
                head.push(ch);
            }
            word = word[head.len()..].to_string();
            word_width = face.text_width(size, &word);
            lines.push(head);
        }
        if word.is_empty() {
            continue;
        }
        let needed = if current.is_empty() {
            word_width
        } else {
            current_width + space + word_width
        };
        if needed > max_width && !current.is_empty() {
            lines.push(std::mem::take(&mut current));
            current_width = 0.0;
        }
        if !current.is_empty() {
            current.push(' ');
            current_width += space;
        }
        current.push_str(&word);
        current_width += word_width;
    }
    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reports::diagram::NodeState;

    /// Where a text baseline may sit: between the footer band and the top margin.
    const BODY_BASELINES: std::ops::RangeInclusive<f32> =
        (MARGIN + FOOTER_BAND)..=(PAGE_HEIGHT - MARGIN);

    fn headers() -> Vec<String> {
        vec!["Hop".to_string(), "Operator".to_string()]
    }

    fn text_of(bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes).to_string()
    }

    /// The page-space y of every drawn text baseline, per page.
    fn baselines(document: &PdfDocument) -> Vec<Vec<(f32, String)>> {
        document.text_lines()
    }

    fn sample() -> PdfDocument {
        let mut document = PdfDocument::new("t");
        document.heading("Heading");
        document.paragraph("body text");
        document.facts(&[("Target".into(), "t1".into())]);
        document.card(Card {
            bar: Tone::Danger,
            title: Some("Likely cause".into()),
            lines: vec![CardLine::new("basis"), CardLine::bullet("reason")],
        });
        document.diagram(&[DiagramNode {
            ttl: 1,
            operator: "AS64500".into(),
            address: Some("192.0.2.1".into()),
            state: NodeState::Blamed,
        }]);
        document.table(&headers(), &[vec!["1".into(), "AS64500".into()]], &[true]);
        document
    }

    #[test]
    fn a_document_is_byte_identical_across_renders() {
        assert_eq!(sample().render(), sample().render());
    }

    #[test]
    fn no_date_or_generated_identifier_reaches_the_file() {
        let bytes = sample().render();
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
    fn standard_fonts_are_referenced_and_none_is_embedded() {
        let bytes = PdfDocument::new("t").render();
        let text = text_of(&bytes);
        assert_eq!(text.matches("/BaseFont /Helvetica").count(), 3);
        assert_eq!(text.matches("/BaseFont /Helvetica-Bold").count(), 1);
        assert_eq!(text.matches("/BaseFont /Helvetica-Oblique").count(), 1);
        assert_eq!(text.matches("/BaseFont /Courier").count(), 1);
        assert_eq!(text.matches("/Encoding /WinAnsiEncoding").count(), 4);
        assert!(
            !text.contains("/FontFile"),
            "a base-14 face must not embed font data"
        );
        assert!(bytes.starts_with(b"%PDF-1.7"));
        assert!(text.trim_end().ends_with("%%EOF"));
    }

    #[test]
    fn every_number_is_written_with_fixed_precision() {
        let text = text_of(&sample().render());
        let numbers = text
            .split(|ch: char| !(ch.is_ascii_digit() || ch == '.' || ch == '-'))
            .filter(|token| token.parse::<f32>().is_ok());
        for token in numbers {
            if let Some((_, decimals)) = token.split_once('.') {
                assert!(decimals.len() <= 3, "{token} has too many decimals");
            }
        }
        assert_eq!(q(1.005_f32 + 0.004), 1.01);
        assert_eq!(q(-0.001), 0.0);
        assert!(q(-0.001).is_sign_positive());
    }

    #[test]
    fn long_tables_break_across_pages_and_repeat_the_header() {
        let rows: Vec<Vec<String>> = (0..200)
            .map(|index| vec![index.to_string(), format!("AS{index}")])
            .collect();
        let mut document = PdfDocument::new("t");
        document.paragraph("intro");
        document.table(&headers(), &rows, &[]);
        let pages = baselines(&document);
        assert!(pages.len() > 1, "200 rows cannot fit on one page");
        for (index, page) in pages.iter().enumerate().skip(1) {
            assert_eq!(
                page[0].1, "Hop",
                "page {index} must start with the repeated header"
            );
            assert_eq!(page[1].1, "Operator");
        }
        for (index, page) in pages.iter().enumerate() {
            for (baseline, text) in page {
                assert!(
                    BODY_BASELINES.contains(baseline),
                    "page {index} draws {text:?} outside the body at {baseline}"
                );
            }
        }
        let text = text_of(&document.render());
        assert_eq!(text.matches("(Hop)").count(), pages.len());
        assert!(text.contains(&format!("Page 1 of {}", pages.len())));
        assert!(text.contains(&format!("Page {0} of {0}", pages.len())));
    }

    #[test]
    fn an_empty_document_still_renders_one_page() {
        let document = PdfDocument::new("t");
        assert_eq!(paginate(&document.pieces()).len(), 1);
        assert!(text_of(&document.render()).contains("Page 1 of 1"));
    }

    #[test]
    fn wide_columns_are_shrunk_to_fit_and_narrow_ones_kept() {
        let wide = "x".repeat(400);
        let table = Table {
            columns: vec![
                Column::new("Hop").right(),
                Column::new("Operator"),
                Column::new("Note"),
            ],
            rows: vec![TableRow::new([String::from("12"), wide.clone(), wide])],
        };
        let widths = column_widths(&table);
        let total: f32 = widths.iter().sum();
        assert!(total <= CONTENT_WIDTH + 0.01, "{total}");
        assert!(widths.iter().all(|width| *width >= MIN_COLUMN));
        // The short column keeps its natural width plus its share of nothing.
        let hop = Face::Bold.text_width(BODY_SIZE, "Hop") + 2.0 * CELL_PAD_X;
        assert!((widths[0] - hop).abs() < 0.01, "{widths:?}");
        assert!((widths[1] - widths[2]).abs() < 0.01);
        // A narrow table is widened to the content width.
        let narrow = Table {
            columns: vec![Column::new("A"), Column::new("B").width(100.0)],
            rows: Vec::new(),
        };
        let widths = column_widths(&narrow);
        assert_eq!(widths[1], 100.0);
        assert!((widths.iter().sum::<f32>() - CONTENT_WIDTH).abs() < 0.01);
    }

    #[test]
    fn long_cells_wrap_instead_of_being_cut() {
        let operator = "AS64500 Example Transit Networks International Holdings Limited ".repeat(4);
        let mut document = PdfDocument::new("t");
        document.table_with(Table {
            columns: vec![
                Column::new("Hop").width(40.0),
                Column::new("Operator").width(120.0),
            ],
            rows: vec![TableRow::new(["1", operator.trim()])],
        });
        let words: Vec<String> = baselines(&document)
            .concat()
            .into_iter()
            .map(|(_, text)| text)
            .collect();
        let joined = words[3..].join(" ");
        assert_eq!(joined, operator.trim(), "every word survives wrapping");
    }

    fn filler(height: f32) -> Piece {
        Piece::flow(height, 0.0, Vec::new())
    }

    #[test]
    fn a_card_is_one_piece_and_moves_whole_to_the_next_page() {
        let card = Card {
            bar: Tone::Danger,
            title: Some("Likely cause".into()),
            lines: (0..6)
                .map(|index| CardLine::bullet(format!("reason {index}")))
                .collect(),
        };
        let mut pieces = vec![filler(BODY_HEIGHT - 40.0)];
        card_pieces(&mut pieces, &card, BLOCK_GAP, &ReportPalette::GLASS);
        assert_eq!(pieces.len(), 2, "a card that fits a page is unbreakable");
        assert!(pieces[1].height > 40.0);
        let pages = paginate(&pieces);
        assert_eq!(pages.len(), 2);
        assert_eq!(pages[1][0].piece, &pieces[1]);
        assert_eq!(
            pages[1][0].top, 0.0,
            "the gap is dropped at the top of a page"
        );
        // Each bullet shares its line with its text.
        let marks = &pieces[1].marks;
        let bullets = marks
            .iter()
            .filter(|mark| matches!(mark, Mark::Text { text, .. } if text == "\u{2022}"))
            .count();
        assert_eq!(bullets, 6);
    }

    #[test]
    fn a_card_taller_than_a_page_splits_between_lines() {
        let card = Card {
            bar: Tone::Warning,
            title: None,
            lines: (0..200)
                .map(|index| CardLine::new(format!("line {index}")))
                .collect(),
        };
        let mut document = PdfDocument::new("t");
        document.card(card);
        let pieces = document.pieces();
        assert_eq!(pieces.len(), 200);
        assert!(pieces.iter().all(|piece| piece.height <= BODY_HEIGHT));
        let pages = baselines(&document);
        assert!(pages.len() > 1);
        for (baseline, _) in pages.concat() {
            assert!(BODY_BASELINES.contains(&baseline));
        }
    }

    #[test]
    fn a_heading_is_kept_with_what_follows() {
        let mut heading = Piece::flow(16.0, 0.0, Vec::new());
        heading.keep_with_next = true;
        let body = Piece::flow(13.0, 0.0, Vec::new());
        // The heading alone would fit at the foot of the page; with what
        // follows it does not, so it moves.
        let pieces = vec![filler(BODY_HEIGHT - 20.0), heading.clone(), body.clone()];
        let pages = paginate(&pieces);
        assert_eq!(pages.len(), 2);
        assert_eq!(pages[1][0].piece, &heading);
        assert_eq!(pages[1][1].piece, &body);
        // Through the document API: a subheading's lines keep with the next.
        let mut document = PdfDocument::new("t");
        document.subheading("Path");
        assert!(document.pieces().iter().all(|piece| piece.keep_with_next));
    }

    #[test]
    fn a_long_path_diagram_spans_pages_without_leaving_the_body() {
        let nodes: Vec<DiagramNode> = (1..=200)
            .map(|ttl| DiagramNode {
                ttl: (ttl % 256) as u8,
                operator: format!("AS{ttl}"),
                address: Some(format!("192.0.2.{}", ttl % 255)),
                state: NodeState::Replied,
            })
            .collect();
        let mut document = PdfDocument::new("t");
        document.diagram(&nodes);
        let pages = baselines(&document);
        assert!(pages.len() > 1);
        for page in &pages {
            for (baseline, _) in page {
                assert!(BODY_BASELINES.contains(baseline));
            }
        }
        let pieces = document.pieces();
        assert!(pieces.iter().all(|piece| piece.height <= BODY_HEIGHT));
        let circles: usize = pieces
            .iter()
            .flat_map(|piece| &piece.marks)
            .filter(|mark| matches!(mark, Mark::Shape { fill: Some(_), .. }))
            .count();
        assert_eq!(circles, 200, "one vector circle per hop");
    }

    #[test]
    fn colours_come_from_the_print_safe_theme() {
        let theme = ReportTheme::default();
        let document = sample().with_theme(&theme);
        let print = *theme.print_safe().colors();
        assert_eq!(document.palette(), &print);
        let text = text_of(&document.render());
        let [r, g, b] = print.danger.pdf();
        assert!(
            text.contains(&format!("{r} {g} {b} RG")),
            "the blamed node is stroked in danger"
        );
        // Text is set in the print ink, never the dark theme's light text.
        let [r, g, b] = print.text.pdf();
        assert!(text.contains(&format!("{r} {g} {b} rg")));
        let [r, g, b] = ReportPalette::GLASS.text.pdf();
        assert!(!text.contains(&format!("{r} {g} {b} rg")));
    }

    #[test]
    fn text_wraps_on_words_and_hard_splits_long_ones() {
        let width = Face::Mono.text_width(10.0, "abc");
        assert_eq!(wrap("a b c", Face::Mono, 10.0, width), vec!["a b", "c"]);
        assert_eq!(
            wrap("abcdefg", Face::Mono, 10.0, width),
            vec!["abc", "def", "g"]
        );
        assert_eq!(wrap("", Face::Mono, 10.0, width), vec![""]);
        // Proportional: "iii" is narrower than "WWW" in Helvetica.
        let room = Face::Regular.text_width(10.0, "WWW");
        assert_eq!(wrap("iiiiiiii WWW", Face::Regular, 10.0, room).len(), 2);
    }

    #[test]
    fn unsupported_characters_become_question_marks_in_the_stream() {
        let mut document = PdfDocument::new("t");
        document.paragraph("caf\u{e9} \u{2192} ok");
        let text = text_of(&document.render());
        // Non-ASCII strings are written as hex: 'caf' e9 ' ? ok'.
        assert!(text.contains("<636166E9203F206F6B>"), "{text}");
        // A replacement is owned up to on the page, and only then.
        assert!(text.contains(&format!("({REPLACED_NOTE})")));
        let mut latin = PdfDocument::new("t");
        latin.paragraph("caf\u{e9} \u{2026} ok");
        assert!(!text_of(&latin.render()).contains(REPLACED_NOTE));
    }

    #[test]
    fn the_header_band_holds_its_text_on_the_accent() {
        let mut document = PdfDocument::new("t");
        document.header(Header {
            badge: "Target went down".into(),
            badge_tone: Tone::Danger,
            title: "Example API ".repeat(30),
            lines: vec!["Not recovered".into()],
        });
        document.paragraph("after");
        let pieces = document.pieces();
        let band = &pieces[0];
        let Mark::Shape {
            fill: Some(fill), ..
        } = &band.marks[0]
        else {
            panic!("the band is drawn first, behind its text");
        };
        assert_eq!(*fill, document.palette().accent);
        let ink = document.palette().accent.ink();
        let titles: Vec<&String> = band
            .marks
            .iter()
            .filter_map(|mark| match mark {
                Mark::Text {
                    text, color, size, ..
                } if *size == HEADING_SIZE => {
                    assert_eq!(*color, ink);
                    Some(text)
                }
                _ => None,
            })
            .collect();
        assert_eq!(titles.len(), TITLE_LINES, "a long title is capped");
        assert!(titles[TITLE_LINES - 1].ends_with(ELLIPSIS));
        for (baseline, text) in baselines(&document).concat() {
            assert!(BODY_BASELINES.contains(&baseline), "{text} at {baseline}");
        }
    }

    #[test]
    fn a_footer_sits_left_of_the_page_number() {
        let document = PdfDocument::new("t").with_footer("Generated by Arcane Uplink");
        let text = text_of(&document.render());
        let footer = text.find("(Generated by Arcane Uplink)").expect("footer");
        let number = text.find("(Page 1 of 1)").expect("page number");
        assert!(footer < number);
        let x = |marker: &str| -> f32 {
            let at = text.find(marker).unwrap();
            let before = &text[..at];
            let td = before.rfind(" Td").unwrap();
            let operands: Vec<&str> = before[..td].split_whitespace().rev().take(2).collect();
            operands[1].parse().unwrap()
        };
        assert_eq!(x("(Generated by Arcane Uplink)"), MARGIN);
        assert!(x("(Page 1 of 1)") > PAGE_WIDTH / 2.0);
    }
}
