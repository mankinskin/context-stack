//! Text forms of [`LabelWidth`] and [`Span`] for command-line and query
//! parameters: `80` or `full`, and `A..B`.

use std::{
    fmt,
    str::FromStr,
};

use super::{
    FullLabel,
    LabelWidth,
    Span,
};

impl LabelWidth {
    /// The maximum label length in chars (`usize::MAX` for `full`).
    pub fn chars(self) -> usize {
        match self {
            LabelWidth::Chars(chars) => chars,
            LabelWidth::Full(FullLabel::Full) => usize::MAX,
        }
    }
}

impl FromStr for LabelWidth {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text == "full" {
            return Ok(LabelWidth::Full(FullLabel::Full));
        }
        text.parse()
            .map(LabelWidth::Chars)
            .map_err(|_| format!("invalid label width '{text}': expected a number or 'full'"))
    }
}

impl fmt::Display for LabelWidth {
    fn fmt(
        &self,
        f: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        match self {
            LabelWidth::Chars(chars) => write!(f, "{chars}"),
            LabelWidth::Full(FullLabel::Full) => f.write_str("full"),
        }
    }
}

impl FromStr for Span {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let invalid = || format!("invalid span '{text}': expected START..END, e.g. 0..200");
        let (start, end) = text.split_once("..").ok_or_else(invalid)?;
        Ok(Span {
            start: start.trim().parse().map_err(|_| invalid())?,
            end: end.trim().parse().map_err(|_| invalid())?,
        })
    }
}

impl fmt::Display for Span {
    fn fmt(
        &self,
        f: &mut fmt::Formatter<'_>,
    ) -> fmt::Result {
        write!(f, "{}..{}", self.start, self.end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Limits;

    #[test]
    fn label_widths_parse_as_numbers_or_full() {
        let limits: Limits = serde_json::from_str(r#"{"label_width": 80}"#).unwrap();
        assert_eq!(limits.label_width, Some(LabelWidth::Chars(80)));
        let limits: Limits = serde_json::from_str(r#"{"label_width": "full"}"#).unwrap();
        assert_eq!(limits.label_width, Some(LabelWidth::Full(FullLabel::Full)));
        assert_eq!(serde_json::to_string(&limits.label_width).unwrap(), r#""full""#);
        assert!(serde_json::from_str::<Limits>(r#"{"label_width": "wide"}"#).is_err());
        assert_eq!("full".parse(), Ok(LabelWidth::Full(FullLabel::Full)));
        assert_eq!("12".parse(), Ok(LabelWidth::Chars(12)));
        assert!("wide".parse::<LabelWidth>().is_err());
    }

    #[test]
    fn spans_parse() {
        assert_eq!("3..10".parse(), Ok(Span { start: 3, end: 10 }));
        assert!("3-10".parse::<Span>().is_err());
        assert!("..10".parse::<Span>().is_err());
        let limits: Limits =
            serde_json::from_str(r#"{"span": {"start": 1, "end": 4}, "max_visited": 9}"#).unwrap();
        assert_eq!(limits.span, Some(Span { start: 1, end: 4 }));
    }
}
