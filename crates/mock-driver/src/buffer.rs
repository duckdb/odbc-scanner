//! Access to the buffers that applications pass.

use odbc_defs::*;

use crate::{
    script::Diagnostic,
    value::{Encoded, Layout},
};

/// Copies bytes to the application, `target` may be unaligned.
///
/// # Safety
///
/// `target` must be valid for writes of `bytes.len()` bytes.
unsafe fn write_bytes(target: SQLPOINTER, bytes: &[u8]) {
    // SAFETY: the caller guarantees the target, which cannot overlap with memory of the driver.
    unsafe {
        target
            .cast::<u8>()
            .copy_from_nonoverlapping(bytes.as_ptr(), bytes.len())
    }
}

/// Writes a value unless the pointer is null, which ODBC allows for most output arguments.
///
/// # Safety
///
/// `target` must be null or valid for writes of `T`.
pub unsafe fn write_optional<T>(target: *mut T, value: T) {
    if !target.is_null() {
        // SAFETY: the caller guarantees a non-null pointer to be valid.
        unsafe { target.write_unaligned(value) }
    }
}

/// How far a value was written.
#[derive(Debug, PartialEq, Eq)]
pub struct Written {
    pub bytes: usize,
    pub truncated: bool,
}

/// Writes the rest of a value from `offset` on, as far as the buffer and the terminator allow.
///
/// # Safety
///
/// `target` must be valid for writes of `buffer_length` bytes, or of the size of the C type for a fixed layout.
pub unsafe fn write_value(
    encoded: &Encoded,
    offset: usize,
    target: SQLPOINTER,
    buffer_length: SQLLEN,
) -> Result<Written, Diagnostic> {
    let invalid_length = || Diagnostic::new("HY090", "[Mock] Invalid string or buffer length");
    if target.is_null() {
        return Err(Diagnostic::new(
            "HY009",
            "[Mock] Invalid use of null pointer",
        ));
    }
    let capacity = usize::try_from(buffer_length).map_err(|_| invalid_length())?;
    let rest = encoded.bytes.get(offset..).unwrap_or_default();
    let room = match encoded.layout {
        Layout::Fixed if capacity != 0 && capacity < rest.len() => return Err(invalid_length()),
        Layout::Fixed => rest.len(),
        Layout::Bytes => capacity,
        Layout::Characters(unit) if !capacity.is_multiple_of(unit) => return Err(invalid_length()),
        Layout::Characters(unit) => match capacity.checked_sub(unit) {
            Some(room) => room,
            None => {
                return Ok(Written {
                    bytes: 0,
                    truncated: true,
                });
            }
        },
    };
    let count = room.min(rest.len());
    // SAFETY: `count` is at most the capacity the caller guarantees, less the terminator.
    unsafe { write_bytes(target, &rest[..count]) };
    if let Layout::Characters(unit) = encoded.layout {
        // SAFETY: `count` leaves room for the terminator.
        unsafe { write_bytes(target.byte_add(count), &[0; 2][..unit]) };
    }
    Ok(Written {
        bytes: count,
        truncated: count < rest.len(),
    })
}

/// Writes text as UTF-16 and tells its full length in bytes, and whether the buffer was too short.
///
/// # Safety
///
/// `target` must be null or valid for writes of `size` bytes.
pub unsafe fn write_text(
    text: &str,
    target: SQLPOINTER,
    size: SQLSMALLINT,
) -> Result<(SQLSMALLINT, bool), Diagnostic> {
    let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_ne_bytes).collect();
    let length = SQLSMALLINT::try_from(bytes.len()).unwrap_or(SQLSMALLINT::MAX - 1);
    if target.is_null() {
        return Ok((length, false));
    }
    let encoded = Encoded {
        bytes,
        layout: Layout::Characters(2),
        warning: None,
    };
    // SAFETY: the caller guarantees the target.
    let written = unsafe { write_value(&encoded, 0, target, size.into()) }?;
    Ok((length, written.truncated))
}

/// Reads UTF-16 text whose length is in characters or `SQL_NTS`.
///
/// # Safety
///
/// `text` must be null or valid for reads of `length` characters, or up to a terminator for `SQL_NTS`.
pub unsafe fn read_text(text: *const SQLWCHAR, length: SQLINTEGER) -> Result<String, Diagnostic> {
    if text.is_null() {
        return Err(Diagnostic::new(
            "HY009",
            "[Mock] Invalid use of null pointer",
        ));
    }
    let count = if length == SQL_NTS {
        // SAFETY: the caller guarantees a terminator.
        (0..)
            .take_while(|index| unsafe { text.add(*index).read() } != 0)
            .count()
    } else {
        usize::try_from(length)
            .map_err(|_| Diagnostic::new("HY090", "[Mock] Invalid string or buffer length"))?
    };
    // SAFETY: the caller guarantees `count` readable characters.
    let units = unsafe { std::slice::from_raw_parts(text, count) };
    Ok(String::from_utf16_lossy(units))
}

/// Copies the bytes of a parameter.
///
/// # Safety
///
/// `source` must be valid for reads of `length` bytes.
pub unsafe fn read_bytes(source: SQLPOINTER, length: usize) -> Vec<u8> {
    if length == 0 {
        return Vec::new();
    }
    // SAFETY: the caller guarantees the source.
    unsafe { std::slice::from_raw_parts(source.cast::<u8>(), length) }.to_vec()
}

/// The length in bytes of terminated text with characters of `unit` bytes.
///
/// # Safety
///
/// `source` must point to text that ends with a terminator.
pub unsafe fn terminated_length(source: SQLPOINTER, unit: usize) -> usize {
    let source = source.cast::<u8>();
    let is_terminator = |index: &usize| {
        // SAFETY: the caller guarantees a terminator, reading stops there.
        (0..unit).all(|byte| unsafe { source.add(index * unit + byte).read() } == 0)
    };
    (0..).take_while(|index| !is_terminator(index)).count() * unit
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(text: &str, unit: usize, offset: usize, length: usize) -> (Vec<u8>, Written) {
        let mut buffer = vec![0xEE; 8];
        let encoded = Encoded {
            bytes: text.as_bytes().to_vec(),
            layout: Layout::Characters(unit),
            warning: None,
        };
        let length = SQLLEN::try_from(length).unwrap();
        // SAFETY: the buffer has at least `length` bytes.
        let written =
            unsafe { write_value(&encoded, offset, buffer.as_mut_ptr().cast(), length) }.unwrap();
        (buffer, written)
    }

    #[test]
    fn text_is_truncated_to_leave_room_for_the_terminator() {
        let (buffer, written) = write("abcdef", 1, 0, 4);
        assert_eq!(buffer, *b"abc\0\xEE\xEE\xEE\xEE");
        assert_eq!(
            written,
            Written {
                bytes: 3,
                truncated: true
            }
        );

        let (buffer, written) = write("abcdef", 1, 3, 4);
        assert_eq!(buffer, *b"def\0\xEE\xEE\xEE\xEE");
        assert_eq!(
            written,
            Written {
                bytes: 3,
                truncated: false
            }
        );

        let (buffer, written) = write("abcdef", 2, 0, 4);
        assert_eq!(buffer, *b"ab\0\0\xEE\xEE\xEE\xEE");
        assert_eq!(
            written,
            Written {
                bytes: 2,
                truncated: true
            }
        );
    }

    #[test]
    fn an_empty_buffer_stays_untouched() {
        let (buffer, written) = write("abc", 1, 0, 0);
        assert_eq!(buffer, [0xEE; 8]);
        assert_eq!(
            written,
            Written {
                bytes: 0,
                truncated: true
            }
        );
    }

    #[test]
    fn fixed_values_need_their_size() {
        let encoded = Encoded {
            bytes: vec![1, 2, 3, 4],
            layout: Layout::Fixed,
            warning: None,
        };
        let mut buffer = [0_u8; 4];
        // SAFETY: the buffer has the size of the value.
        let result = unsafe { write_value(&encoded, 0, buffer.as_mut_ptr().cast(), 2) };
        assert_eq!(result.unwrap_err().state, "HY090");
        assert_eq!(buffer, [0; 4]);
    }

    #[test]
    fn terminated_text_is_measured() {
        let wide: Vec<u16> = "añ😀\0x".encode_utf16().collect();
        // SAFETY: both texts have a terminator.
        unsafe {
            assert_eq!(terminated_length(wide.as_ptr().cast_mut().cast(), 2), 8);
            assert_eq!(read_text(wide.as_ptr(), SQL_NTS).unwrap(), "añ😀");
        }
    }
}
