//! Text and metadata of a PDF.
//!
//! `lopdf` reads the file; its own text extraction ignores where text is placed, so that lines set
//! with `Td` or `Tm`, as most programs write them, run together. This follows the text position
//! instead, and derives line breaks and word gaps from it.
mod font;

use std::{collections::HashMap, rc::Rc};

use cyberfriend_core::app::documents::model::{Metadata, SkipReason};
use lopdf::{
    DecompressError, Dictionary, Document, Error, LoadOptions, Object, ObjectId, Stream,
    content::{Content, Operation},
    decode_text_string,
};

use font::Font;

/// Largest size one stream may decompress to: drawings are larger than the text in them.
const MAX_STREAM_BYTES: usize = 75_000_000;

/// How deep forms may be placed inside forms.
const MAX_FORM_DEPTH: usize = 8;

/// Smallest gap that separates two words, relative to the font size.
const WORD_GAP: f64 = 0.15;

/// Smallest vertical move that starts a new line, relative to the larger of the two font sizes.
/// Superscripts are below it.
const LINE_GAP: f64 = 0.5;

pub fn load(data: &[u8]) -> Result<Document, SkipReason> {
    let options = LoadOptions::with_max_decompressed_size(MAX_STREAM_BYTES);
    Document::load_mem_with_options(data, options).map_err(skip_reason)
}

fn skip_reason(error: Error) -> SkipReason {
    match error {
        Error::Decompress(DecompressError::MemoryLimitExceeded { .. }) => {
            SkipReason::ExtractedTooLarge
        }
        _ => SkipReason::ParserFailed,
    }
}

/// The document information dictionary: every value that is text or a name.
pub fn metadata(document: &Document) -> Metadata {
    let info = document
        .trailer
        .get_deref(b"Info", document)
        .and_then(Object::as_dict);
    let Ok(info) = info else {
        return Metadata::new();
    };
    info.iter()
        .filter_map(|(key, value)| {
            let value = match value {
                Object::Name(name) => format!("/{}", String::from_utf8_lossy(name)),
                other => decode_text_string(other).ok()?,
            };
            let key = String::from_utf8_lossy(key);
            Some((key.trim_start_matches('/').to_owned(), value))
        })
        .collect()
}

/// The text of one page, abandoned once it is longer than `max_bytes`.
pub fn page_text(
    document: &Document,
    page: ObjectId,
    max_bytes: usize,
) -> Result<String, SkipReason> {
    let (own, inherited) = document.get_page_resources(page).map_err(skip_reason)?;
    let resources = own.or_else(|| document.get_dictionary(*inherited.first()?).ok());
    let content = document
        .get_page_content_with_limit(page, MAX_STREAM_BYTES)
        .map_err(skip_reason)?;
    let mut text = PageText {
        document,
        max_bytes,
        out: String::new(),
        last: None,
    };
    text.draw(&content, resources, IDENTITY, 0)?;
    Ok(text.out)
}

/// `[a b c d e f]` of an affine transformation, as PDF writes it.
type Matrix = [f64; 6];

const IDENTITY: Matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

/// `first`, and then `second`.
fn compose(first: Matrix, second: Matrix) -> Matrix {
    let [a, b, c, d, e, f] = first;
    let [g, h, i, j, k, l] = second;
    [
        a * g + b * i,
        a * h + b * j,
        c * g + d * i,
        c * h + d * j,
        e * g + f * i + k,
        e * h + f * j + l,
    ]
}

fn moved(x: f64, y: f64, matrix: Matrix) -> Matrix {
    compose([1.0, 0.0, 0.0, 1.0, x, y], matrix)
}

/// The part of the graphics state that `q` saves and `Q` restores.
#[derive(Clone)]
struct State<'a> {
    page: Matrix,
    font: Option<Rc<Font<'a>>>,
    size: f64,
    leading: f64,
    char_spacing: f64,
    word_spacing: f64,
}

/// Where the last shown text ended.
struct End {
    x: f64,
    y: f64,
    height: f64,
}

struct PageText<'a> {
    document: &'a Document,
    max_bytes: usize,
    out: String,
    last: Option<End>,
}

/// One content stream being read.
struct Drawing<'a, 'page> {
    page: &'page mut PageText<'a>,
    resources: Option<&'a Dictionary>,
    fonts: HashMap<Vec<u8>, Option<Rc<Font<'a>>>>,
    state: State<'a>,
    saved: Vec<State<'a>>,
    /// The text matrix, and that of the start of the line.
    text: Matrix,
    line: Matrix,
    depth: usize,
}

impl<'a> PageText<'a> {
    /// A content stream that breaks off keeps the text before that point.
    fn draw(
        &mut self,
        content: &[u8],
        resources: Option<&'a Dictionary>,
        page: Matrix,
        depth: usize,
    ) -> Result<(), SkipReason> {
        let mut drawing = Drawing {
            page: self,
            resources,
            fonts: HashMap::new(),
            state: State {
                page,
                font: None,
                size: 1.0,
                leading: 0.0,
                char_spacing: 0.0,
                word_spacing: 0.0,
            },
            saved: Vec::new(),
            text: IDENTITY,
            line: IDENTITY,
            depth,
        };
        for operation in Content::decode_iter(content).map_while(Result::ok) {
            drawing.apply(&operation)?;
        }
        Ok(())
    }

    /// Adds text that starts at `(x, y)`, after the line break or space its position implies.
    fn push(&mut self, text: &str, x: f64, y: f64, height: f64) -> Result<(), SkipReason> {
        if let Some(last) = &self.last
            && !self.out.is_empty()
        {
            if (y - last.y).abs() > LINE_GAP * height.max(last.height) {
                self.out.push('\n');
            } else if (x - last.x > WORD_GAP * height || last.x - x > height)
                && !self.out.ends_with(char::is_whitespace)
            {
                self.out.push(' ');
            }
        }
        self.out.push_str(text);
        if self.out.len() > self.max_bytes {
            return Err(SkipReason::ExtractedTooLarge);
        }
        Ok(())
    }
}

/// The operand at `index` as a number; a missing or mistyped one counts as zero.
fn number(operation: &Operation, index: usize) -> f64 {
    operation
        .operands
        .get(index)
        .and_then(|operand| operand.as_float_f64().ok())
        .unwrap_or(0.0)
}

fn matrix(operands: &[Object]) -> Option<Matrix> {
    let numbers: Vec<_> = operands
        .iter()
        .map_while(|operand| operand.as_float_f64().ok())
        .collect();
    numbers.try_into().ok()
}

impl<'a> Drawing<'a, '_> {
    fn apply(&mut self, operation: &Operation) -> Result<(), SkipReason> {
        let operands = &operation.operands;
        match operation.operator.as_str() {
            "q" => self.saved.push(self.state.clone()),
            "Q" => self.state = self.saved.pop().unwrap_or_else(|| self.state.clone()),
            "cm" => {
                let change = matrix(operands).unwrap_or(IDENTITY);
                self.state.page = compose(change, self.state.page);
            }
            "BT" => self.start_line(IDENTITY),
            "Tf" => self.set_font(operation),
            "TL" => self.state.leading = number(operation, 0),
            "Tc" => self.state.char_spacing = number(operation, 0),
            "Tw" => self.state.word_spacing = number(operation, 0),
            "Tm" => self.start_line(matrix(operands).unwrap_or(IDENTITY)),
            "Td" => self.move_line(number(operation, 0), number(operation, 1)),
            "TD" => {
                self.state.leading = -number(operation, 1);
                self.move_line(number(operation, 0), number(operation, 1));
            }
            "T*" => self.next_line(),
            "Tj" | "TJ" => self.show_all(operands)?,
            "'" => {
                self.next_line();
                self.show_all(operands)?;
            }
            "\"" => {
                self.state.word_spacing = number(operation, 0);
                self.state.char_spacing = number(operation, 1);
                self.next_line();
                self.show_all(operands.get(2..).unwrap_or_default())?;
            }
            "Do" => self.place_form(operands)?,
            _ => {}
        }
        Ok(())
    }

    fn start_line(&mut self, matrix: Matrix) {
        self.text = matrix;
        self.line = matrix;
    }

    fn move_line(&mut self, x: f64, y: f64) {
        self.start_line(moved(x, y, self.line));
    }

    fn next_line(&mut self) {
        self.move_line(0.0, -self.state.leading);
    }

    fn set_font(&mut self, operation: &Operation) {
        self.state.size = number(operation, 1);
        let Some(Ok(name)) = operation.operands.first().map(Object::as_name) else {
            self.state.font = None;
            return;
        };
        if !self.fonts.contains_key(name) {
            let font = self
                .resources
                .and_then(|resources| Font::load(self.page.document, resources, name));
            self.fonts.insert(name.to_vec(), font.map(Rc::new));
        }
        self.state.font = self.fonts[name].clone();
    }

    /// Shows strings; the numbers between them, in `TJ`, move the text position.
    fn show_all(&mut self, operands: &[Object]) -> Result<(), SkipReason> {
        for operand in operands {
            match operand {
                Object::Array(items) => {
                    for item in items {
                        self.show(item)?;
                    }
                }
                item => self.show(item)?,
            }
        }
        Ok(())
    }

    fn show(&mut self, item: &Object) -> Result<(), SkipReason> {
        if let Ok(shift) = item.as_float_f64() {
            self.text = moved(-shift / 1000.0 * self.state.size, 0.0, self.text);
            return Ok(());
        }
        let (Ok(bytes), Some(font)) = (item.as_str(), self.state.font.clone()) else {
            return Ok(());
        };
        let start = compose(self.text, self.state.page);
        let height = (start[2].hypot(start[3]) * self.state.size).abs();
        let text = font.decode(bytes);
        self.text = moved(self.advance(&font, bytes), 0.0, self.text);
        if text.is_empty() {
            return Ok(());
        }
        self.page.push(&text, start[4], start[5], height)?;
        let end = compose(self.text, self.state.page);
        self.page.last = Some(End {
            x: end[4],
            y: end[5],
            height,
        });
        Ok(())
    }

    fn advance(&self, font: &Font<'_>, bytes: &[u8]) -> f64 {
        font.widths(bytes)
            .map(|(width, is_space)| {
                let word_spacing = if is_space {
                    self.state.word_spacing
                } else {
                    0.0
                };
                width / 1000.0 * self.state.size + self.state.char_spacing + word_spacing
            })
            .sum()
    }

    /// Text can sit in a form, a content stream of its own that a page places.
    fn place_form(&mut self, operands: &[Object]) -> Result<(), SkipReason> {
        let Some(form) = operands.first().and_then(|name| self.form(name)) else {
            return Ok(());
        };
        if self.depth >= MAX_FORM_DEPTH {
            return Err(SkipReason::TooDeep);
        }
        let document = self.page.document;
        let content = form
            .get_plain_content_with_limit(MAX_STREAM_BYTES)
            .map_err(skip_reason)?;
        let placed = form
            .dict
            .get_deref(b"Matrix", document)
            .and_then(Object::as_array)
            .ok()
            .and_then(|operands| matrix(operands))
            .unwrap_or(IDENTITY);
        let resources = form
            .dict
            .get_deref(b"Resources", document)
            .and_then(Object::as_dict)
            .ok()
            .or(self.resources);
        let page = compose(placed, self.state.page);
        self.page.draw(&content, resources, page, self.depth + 1)
    }

    fn form(&self, name: &Object) -> Option<&'a Stream> {
        let document = self.page.document;
        let stream = self
            .resources?
            .get_deref(b"XObject", document)
            .and_then(Object::as_dict)
            .and_then(|objects| objects.get_deref(name.as_name()?, document))
            .and_then(Object::as_stream)
            .ok()?;
        let subtype = stream.dict.get(b"Subtype").and_then(Object::as_name);
        (subtype.ok()? == b"Form").then_some(stream)
    }
}
