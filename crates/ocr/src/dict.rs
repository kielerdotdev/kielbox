//! Character dictionaries for CTC recognition models.
//!
//! PaddleOCR dictionaries have one character per line. Class 0 of the model output is
//! the CTC blank, classes `1..=n` are the dictionary lines in order, and most models
//! (`use_space_char`) add a space as the last class.

use crate::OcrError;
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dictionary {
    /// Index `i` is model class `i + 1`.
    chars: Vec<String>,
}

impl Dictionary {
    /// Parses dictionary text. Only line endings are stripped, so a line holding a
    /// single space stays a space; a UTF-8 byte-order mark is ignored. Empty lines are
    /// kept (they occupy a class) except a single trailing newline.
    pub fn parse(text: &str) -> Result<Self, OcrError> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut chars: Vec<String> = text
            .split('\n')
            .map(|l| l.strip_suffix('\r').unwrap_or(l).to_owned())
            .collect();
        if chars.last().is_some_and(String::is_empty) {
            chars.pop();
        }
        if chars.iter().all(String::is_empty) {
            return Err(OcrError::Model("character dictionary is empty".into()));
        }
        Ok(Self { chars })
    }

    pub fn load(path: &Path) -> Result<Self, OcrError> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| OcrError::Model(format!("{}: {e}", path.display())))?;
        Self::parse(&text)
    }

    pub fn len(&self) -> usize {
        self.chars.len()
    }

    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }

    /// Fits the dictionary to a model with `classes` outputs: blank + dictionary, plus
    /// a trailing space class when there is one more output.
    pub fn for_classes(mut self, classes: usize) -> Result<Self, OcrError> {
        match classes.checked_sub(self.chars.len()) {
            Some(1) => Ok(self),
            Some(2) => {
                self.chars.push(" ".into());
                Ok(self)
            }
            _ => Err(OcrError::Model(format!(
                "the recognition model has {classes} classes but the dictionary has {} characters \
                 (expected {} or {}); use the dictionary that belongs to the model",
                self.chars.len(),
                self.chars.len() + 1,
                self.chars.len() + 2
            ))),
        }
    }

    /// The text for model class `class`, or `None` for the blank and unknown classes.
    pub fn get(&self, class: usize) -> Option<&str> {
        class
            .checked_sub(1)
            .and_then(|i| self.chars.get(i))
            .map(String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lines_keeping_spaces_and_dropping_bom_and_crlf() {
        let d = Dictionary::parse("\u{feff}a\r\nb\n \n中\n").unwrap();
        assert_eq!(d.len(), 4);
        assert_eq!(d.get(0), None);
        assert_eq!(d.get(1), Some("a"));
        assert_eq!(d.get(3), Some(" "));
        assert_eq!(d.get(4), Some("中"));
        assert_eq!(d.get(5), None);
    }

    #[test]
    fn fits_model_classes_or_reports_mismatch() {
        let d = Dictionary::parse("a\nb\nc").unwrap();
        assert_eq!(d.clone().for_classes(4).unwrap().len(), 3);
        let spaced = d.clone().for_classes(5).unwrap();
        assert_eq!(spaced.get(4), Some(" "));
        let err = d.for_classes(9).unwrap_err().to_string();
        assert!(
            err.contains("9 classes") && err.contains("3 characters"),
            "{err}"
        );
        assert!(Dictionary::parse("").is_err());
        assert!(Dictionary::parse("\n").is_err());
    }

    #[test]
    fn load_reports_the_path() {
        let err = Dictionary::load(Path::new("/nonexistent/kielbox/dict.txt"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("/nonexistent/kielbox/dict.txt"), "{err}");
    }
}
