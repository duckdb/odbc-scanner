use odbc_defs::SQLWCHAR;

/// UTF-16 text with a terminating NUL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WideText(Vec<SQLWCHAR>);

impl WideText {
    pub fn new(text: &str) -> Self {
        Self(text.encode_utf16().chain([0]).collect())
    }

    /// The number of code units before the NUL.
    pub fn len(&self) -> usize {
        self.0.len() - 1
    }

    /// The size in bytes, without the NUL.
    pub fn byte_len(&self) -> usize {
        self.len() * size_of::<SQLWCHAR>()
    }

    pub fn as_units(&self) -> &[SQLWCHAR] {
        &self.0[..self.len()]
    }

    pub fn as_mut_ptr(&mut self) -> *mut SQLWCHAR {
        self.0.as_mut_ptr()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widens_text_outside_the_bmp() {
        let wide = WideText::new("a\u{e9}\u{1f986}");
        assert_eq!(wide.as_units(), [0x61, 0xe9, 0xd83e, 0xdd86]);
        assert_eq!(wide.len(), 4);
        assert_eq!(wide.byte_len(), 8);
    }

    #[test]
    fn empty_text_is_a_lone_nul() {
        let wide = WideText::new("");
        assert_eq!((wide.len(), wide.byte_len()), (0, 0));
        assert!(wide.as_units().is_empty());
    }
}
