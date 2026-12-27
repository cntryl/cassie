//! `to_char` for numbers, after `NUM_processor` in `PostgreSQL`'s `formatting.c`
//! in the C locale.

/// A number to format.
#[derive(Debug, Clone, Copy)]
pub enum Number<'a> {
    /// The plain decimal text of an integer or a `NUMERIC`.
    Exact(&'a str),
    /// A binary number with this many reliable decimal digits.
    Binary { value: f64, digits: usize },
}

/// A picture that cannot be used, with the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PictureError {
    Syntax(String),
    Unsupported(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Node<'a> {
    Digit {
        zero: bool,
    },
    Decimal,
    Group,
    Minus,
    Plus,
    Sign,
    Currency,
    /// `S`, `PR` and `FM` act through the picture as a whole, and `C` shows nothing.
    Marker,
    Literal(&'a str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SignPlace {
    None,
    Before,
    After,
    /// `PR`: angle brackets around a negative number.
    Around,
}

/// The signs that have a place of their own: `MI`, `PL` and `PR`.
#[derive(Debug, Default)]
struct Marks {
    minus: bool,
    plus: bool,
    bracket: bool,
}

#[derive(Debug)]
struct Picture<'a> {
    nodes: Vec<Node<'a>>,
    whole: usize,
    fraction: usize,
    zero_start: Option<usize>,
    zero_end: usize,
    decimal: bool,
    fill: bool,
    marks: Marks,
    sign: SignPlace,
    digits_before_sign: usize,
}

const WORDS: [(&str, Option<Node<'static>>); 21] = [
    (",", Some(Node::Group)),
    (".", Some(Node::Decimal)),
    ("0", Some(Node::Digit { zero: true })),
    ("9", Some(Node::Digit { zero: false })),
    ("EEEE", None),
    ("FM", Some(Node::Marker)),
    ("MI", Some(Node::Minus)),
    ("PL", Some(Node::Plus)),
    ("PR", Some(Node::Marker)),
    ("RN", None),
    ("SG", Some(Node::Sign)),
    ("SP", None),
    ("TH", None),
    ("B", None),
    ("C", Some(Node::Marker)),
    ("D", Some(Node::Decimal)),
    ("G", Some(Node::Group)),
    ("L", Some(Node::Currency)),
    ("S", Some(Node::Marker)),
    ("V", None),
    ("$", Some(Node::Literal("$"))),
];

impl<'a> Picture<'a> {
    fn parse(template: &'a str) -> Result<Self, PictureError> {
        let mut picture = Self {
            nodes: Vec::new(),
            whole: 0,
            fraction: 0,
            zero_start: None,
            zero_end: 0,
            decimal: false,
            fill: false,
            marks: Marks::default(),
            sign: SignPlace::None,
            digits_before_sign: 0,
        };
        let mut rest = template;
        while let Some(first) = rest.chars().next() {
            if first == '"' {
                rest = picture.quoted(&rest[1..]);
                continue;
            }
            if rest.starts_with("\\\"") {
                picture.nodes.push(Node::Literal(&rest[1..2]));
                rest = &rest[2..];
                continue;
            }
            let word = WORDS.iter().find(|(word, _)| {
                rest.get(..word.len())
                    .is_some_and(|start| start.eq_ignore_ascii_case(word))
            });
            match word {
                Some((word, Some(node))) => {
                    picture.add(word, *node)?;
                    rest = &rest[word.len()..];
                }
                Some((word, None)) => {
                    return Err(PictureError::Unsupported(format!(
                        "\"{word}\" in the number format \"{template}\" is not supported in to_char"
                    )));
                }
                None => {
                    let (literal, tail) = rest.split_at(first.len_utf8());
                    picture.nodes.push(Node::Literal(literal));
                    rest = tail;
                }
            }
        }
        Ok(picture)
    }

    /// Text in double quotes stands for itself.
    fn quoted(&mut self, mut rest: &'a str) -> &'a str {
        while let Some(end) = rest.find(['"', '\\']) {
            self.nodes.push(Node::Literal(&rest[..end]));
            let tail = &rest[end + 1..];
            if rest.as_bytes()[end] == b'"' {
                return tail;
            }
            // A backslash keeps the next character.
            let next = tail.chars().next().map_or(0, char::len_utf8);
            self.nodes.push(Node::Literal(&tail[..next]));
            rest = &tail[next..];
        }
        self.nodes.push(Node::Literal(rest));
        ""
    }

    fn add(&mut self, word: &str, node: Node<'a>) -> Result<(), PictureError> {
        let refuse = |message: &str| Err(PictureError::Syntax(message.to_owned()));
        match node {
            Node::Digit { zero } => {
                if self.marks.bracket {
                    return refuse("a digit must be ahead of \"PR\"");
                }
                if zero && self.zero_start.is_none() && !self.decimal {
                    self.zero_start = Some(self.whole);
                }
                if self.decimal {
                    self.fraction += 1;
                } else {
                    self.whole += 1;
                }
                if zero {
                    self.zero_end = self.whole + self.fraction;
                }
            }
            Node::Decimal => {
                if self.decimal {
                    return refuse("multiple decimal points");
                }
                self.decimal = true;
            }
            Node::Minus | Node::Plus | Node::Sign => {
                if self.sign != SignPlace::None {
                    return refuse("cannot use \"S\" and \"PL\"/\"MI\"/\"SG\"/\"PR\" together");
                }
                self.marks.minus |= node != Node::Plus;
                self.marks.plus |= node != Node::Minus;
            }
            Node::Marker if word == "FM" => self.fill = true,
            Node::Marker if word == "PR" => {
                if self.sign != SignPlace::None || self.marks.plus || self.marks.minus {
                    return refuse("cannot use \"PR\" and \"S\"/\"PL\"/\"MI\"/\"SG\" together");
                }
                self.marks.bracket = true;
            }
            Node::Marker if word == "C" => {}
            Node::Marker => {
                if self.sign != SignPlace::None {
                    return refuse("cannot use \"S\" twice");
                }
                if self.marks.plus || self.marks.minus || self.marks.bracket {
                    return refuse("cannot use \"S\" and \"PL\"/\"MI\"/\"SG\"/\"PR\" together");
                }
                self.sign = if self.decimal {
                    SignPlace::After
                } else {
                    self.digits_before_sign = self.whole;
                    SignPlace::Before
                };
            }
            Node::Group | Node::Currency | Node::Literal(_) => {}
        }
        self.nodes.push(node);
        Ok(())
    }
}

/// Rounds a plain decimal text to `places` digits after the point, half away
/// from zero, and pads it.
fn rounded(text: &str, places: usize) -> String {
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    let mut digits = whole.as_bytes().to_vec();
    digits.extend(fraction.bytes().chain(std::iter::repeat(b'0')).take(places));
    if fraction
        .as_bytes()
        .get(places)
        .is_some_and(|digit| *digit >= b'5')
    {
        let mut carry = true;
        for digit in digits.iter_mut().rev() {
            if *digit == b'9' {
                *digit = b'0';
            } else {
                *digit += 1;
                carry = false;
                break;
            }
        }
        if carry {
            digits.insert(0, b'1');
        }
    }
    let mut output = String::from_utf8(digits).unwrap_or_default();
    if places > 0 {
        output.insert(output.len() - places, '.');
    }
    output
}

struct Writer<'p> {
    picture: &'p Picture<'p>,
    number: Vec<u8>,
    negative: bool,
    position: usize,
    current: usize,
    leading: usize,
    count: usize,
    last_relevant: Option<usize>,
    sign_written: bool,
    in_number: bool,
    sign: SignPlace,
    output: String,
}

impl Writer<'_> {
    fn at(&self, index: usize) -> u8 {
        self.number.get(index).copied().unwrap_or(0)
    }

    /// `0.1` in `9.9` shows a blank for its leading zero.
    fn hides_zero(&self) -> bool {
        self.picture.zero_start.is_none()
            && self.position == 0
            && self.at(0) == b'0'
            && self.picture.fraction != 0
    }

    fn ends_at_point(&self) -> bool {
        self.last_relevant.is_some_and(|last| self.at(last) == b'.')
    }

    fn write_sign(&mut self) {
        let fill = self.picture.fill;
        let starts = self.current >= self.leading || self.picture.zero_start == Some(self.current);
        if self.sign_written || !starts || (self.hides_zero() && !self.ends_at_point()) {
            return;
        }
        match self.sign {
            SignPlace::Before => {
                self.output.push(if self.negative { '-' } else { '+' });
            }
            SignPlace::After => return,
            SignPlace::Around => {
                self.output.push(if self.negative { '<' } else { ' ' });
            }
            SignPlace::None if self.negative => self.output.push('-'),
            SignPlace::None if !fill => self.output.push(' '),
            SignPlace::None => {}
        }
        self.sign_written = true;
    }

    fn digit(&mut self, zero: bool) {
        let fill = self.picture.fill;
        self.in_number = false;
        self.write_sign();
        let zeros = self
            .picture
            .zero_start
            .is_some_and(|start| start <= self.current);
        if self.current < self.leading {
            if zeros {
                self.output.push('0');
                self.in_number = true;
            } else if !fill {
                self.output.push(' ');
            }
        } else {
            if self.at(self.position) == b'.' {
                if !self.ends_at_point() || fill {
                    self.output.push('.');
                }
            } else if self.last_relevant.is_some_and(|last| self.position > last) && !zero {
                // FM drops the zeros at the end.
            } else if self.hides_zero() {
                if !fill {
                    self.output.push(' ');
                } else if self.ends_at_point() {
                    self.output.push('0');
                }
            } else if let Some(digit) = self.number.get(self.position) {
                self.output.push(char::from(*digit));
                self.in_number = true;
            }
            if self.position < self.number.len() {
                self.position += 1;
            }
        }
        let end = if self.last_relevant == Some(self.position) {
            self.current
        } else {
            self.count + usize::from(self.leading > 0) + usize::from(self.picture.decimal)
        };
        if self.current + 1 == end {
            if self.sign_written && self.sign == SignPlace::Around {
                self.output.push(if self.negative { '>' } else { ' ' });
            } else if self.sign == SignPlace::After {
                self.output.push(if self.negative { '-' } else { '+' });
            }
        }
        self.current += 1;
    }

    fn run(mut self) -> String {
        let fill = self.picture.fill;
        for node in &self.picture.nodes {
            let written = match *node {
                Node::Digit { zero } => {
                    self.digit(zero);
                    None
                }
                Node::Decimal => {
                    self.digit(false);
                    None
                }
                Node::Group => match (self.in_number, fill) {
                    (true, _) => Some(","),
                    (false, true) => None,
                    (false, false) => Some(" "),
                },
                Node::Minus if self.negative => Some("-"),
                Node::Plus if !self.negative => Some("+"),
                Node::Minus | Node::Plus => (!fill).then_some(" "),
                Node::Sign => Some(if self.negative { "-" } else { "+" }),
                Node::Currency => Some(" "),
                Node::Marker => None,
                Node::Literal(text) => Some(text),
            };
            self.output.push_str(written.unwrap_or_default());
        }
        self.output
    }
}

/// The longest template that `PostgreSQL` accepts for a number is bounded by its
/// output; this bounds both.
const MAX_TEMPLATE_BYTES: usize = 4096;

/// Formats `number` by `template`.
///
/// # Errors
///
/// Returns why the picture is wrong or not supported.
pub fn to_char(number: Number<'_>, template: &str) -> Result<String, PictureError> {
    if template.is_empty() {
        return Ok(String::new());
    }
    if template.len() > MAX_TEMPLATE_BYTES {
        return Err(PictureError::Syntax("number format is too long".to_owned()));
    }
    let mut picture = Picture::parse(template)?;
    let (negative, number) = match number {
        Number::Exact(text) => {
            let digits = text.strip_prefix('-').unwrap_or(text);
            let number = if digits.starts_with(|first: char| first.is_ascii_digit()) {
                rounded(digits, picture.fraction)
            } else {
                digits.to_owned()
            };
            let zero = number.bytes().all(|digit| matches!(digit, b'0' | b'.'));
            (digits.len() < text.len() && !zero, number)
        }
        Number::Binary { value, digits } => {
            let size = value.abs();
            let show = |places: usize| {
                if size.is_infinite() {
                    "Infinity".to_owned()
                } else {
                    format!("{size:.places$}")
                }
            };
            picture.fraction = picture.fraction.min(digits.saturating_sub(show(0).len()));
            (value < 0.0, show(picture.fraction))
        }
    };
    let whole = number.find('.').unwrap_or(number.len());
    let number = if whole > picture.whole {
        let mut filled = "#"
            .repeat(picture.whole + picture.fraction + 1)
            .into_bytes();
        filled[picture.whole] = b'.';
        filled
    } else {
        number.into_bytes()
    };
    let leading = picture.whole.saturating_sub(whole);
    let last_relevant = (picture.fill && picture.decimal)
        .then(|| number.iter().position(|byte| *byte == b'.'))
        .flatten()
        .map(|point| {
            let last = number
                .iter()
                .rposition(|byte| *byte != b'0')
                .map_or(point, |last| last.max(point));
            if picture.zero_end > leading {
                last.max((number.len() - 1).min(picture.zero_end - leading))
            } else {
                last
            }
        });
    let bracket = picture.marks.bracket && (negative || !picture.fill);
    let own_sign = picture.marks.plus || picture.marks.minus;
    let sign_written = if own_sign {
        !picture.marks.plus || picture.marks.minus
    } else {
        !negative && picture.fill && picture.sign == SignPlace::None
    };
    let sign = if picture.sign == SignPlace::Before && picture.whole == picture.digits_before_sign {
        SignPlace::After
    } else if bracket {
        SignPlace::Around
    } else {
        picture.sign
    };
    let count = (picture.whole + picture.fraction).saturating_sub(1)
        + usize::from(!sign_written && leading == 0);
    let writer = Writer {
        picture: &picture,
        number,
        negative,
        position: 0,
        current: 0,
        leading,
        count,
        last_relevant,
        sign_written,
        in_number: false,
        sign,
        output: String::with_capacity(template.len() + 2),
    };
    Ok(writer.run())
}

#[cfg(test)]
mod tests {
    use super::{to_char, Number, PictureError};

    fn number<'a>(kind: &str, text: &'a str) -> Number<'a> {
        let value = text.parse().unwrap_or(f64::NAN);
        match kind {
            "float8" => Number::Binary { value, digits: 15 },
            "float4" => Number::Binary {
                value: f64::from(text.parse().unwrap_or(f32::NAN)),
                digits: 6,
            },
            _ => Number::Exact(text),
        }
    }

    /// Refs #2496. The cases hold the answers of `PostgreSQL` 19 with
    /// `lc_monetary` set to `C`.
    #[test]
    fn should_format_numbers_as_postgresql_does() {
        // Arrange
        let cases = include_str!("number_format_cases.tsv");

        // Act
        let differences = cases
            .lines()
            .filter_map(|line| {
                let mut fields = line.split('\t');
                let mut next = || fields.next().unwrap_or_default();
                let (kind, value, template, expected) = (next(), next(), next(), next());
                let shown = match to_char(number(kind, value), template) {
                    Ok(text) => format!("[{text}]"),
                    Err(PictureError::Syntax(_)) => "ERROR 42601".to_owned(),
                    Err(PictureError::Unsupported(message)) => message,
                };
                (shown != expected).then(|| format!("{line}: {shown}"))
            })
            .collect::<Vec<_>>();

        // Assert
        assert!(differences.is_empty(), "{differences:#?}");
    }

    #[test]
    fn should_name_an_unsupported_picture() {
        // Arrange
        let number = Number::Exact("5");

        // Act
        let shown = to_char(number, "9.9EEEE");

        // Assert
        assert_eq!(
            shown,
            Err(PictureError::Unsupported(
                "\"EEEE\" in the number format \"9.9EEEE\" is not supported in to_char".to_owned()
            ))
        );
    }
}
