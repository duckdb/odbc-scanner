//! Numbers in the formats of C's `printf`.

use std::fmt;

/// Formats like `%f`.
pub struct Fixed(pub f64);

impl fmt::Display for Fixed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self(value) = *self;
        if value.is_finite() {
            write!(f, "{value:.6}")
        } else {
            write_non_finite(value, f)
        }
    }
}

/// Formats like `%.{PRECISION}g`.
pub struct General<const PRECISION: usize>(pub f64);

impl<const PRECISION: usize> fmt::Display for General<PRECISION> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self(value) = *self;
        if !value.is_finite() {
            return write_non_finite(value, f);
        }
        if value == 0.0 {
            return f.write_str(if value.is_sign_negative() { "-0" } else { "0" });
        }

        // The exponent after rounding to the precision decides about the notation.
        let scientific = format!("{value:.*e}", PRECISION - 1);
        let (mantissa, exponent) = scientific.split_once('e').expect("`e` formatting has an exponent");
        let exponent: i32 = exponent.parse().expect("`e` formatting has an integer exponent");
        if exponent < -4 || exponent >= PRECISION as i32 {
            let sign = if exponent < 0 { '-' } else { '+' };
            return write!(f, "{}e{sign}{:02}", trim_fraction(mantissa), exponent.abs());
        }

        let decimals = (PRECISION as i32 - 1 - exponent) as usize;
        f.write_str(trim_fraction(&format!("{value:.decimals$}")))
    }
}

fn write_non_finite(value: f64, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    if value.is_nan() {
        f.write_str(if value.is_sign_negative() { "-nan" } else { "nan" })
    } else {
        write!(f, "{value}")
    }
}

fn trim_fraction(number: &str) -> &str {
    if number.contains('.') {
        number.trim_end_matches('0').trim_end_matches('.')
    } else {
        number
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_doubles_like_c() {
        let cases = [
            (0.1, "0.10000000000000001"),
            (0.5, "0.5"),
            (100.0, "100"),
            (1e16, "10000000000000000"),
            (1e17, "1e+17"),
            (1.5e300, "1.5000000000000001e+300"),
        ];
        for (value, expected) in cases {
            assert_eq!(General::<17>(value).to_string(), expected);
        }
        assert_eq!(Fixed(1.5).to_string(), "1.500000");
        assert_eq!(Fixed(f64::NAN).to_string(), "nan");
    }

    #[test]
    fn formats_floats_like_c() {
        let cases = [
            (1e-5, "1e-05"),
            (0.0001, "0.0001"),
            (-123.456, "-123.456"),
            (999_999_999.6, "1e+09"),
            (0.0, "0"),
            (-0.0, "-0"),
            (f64::INFINITY, "inf"),
            (f64::NEG_INFINITY, "-inf"),
            (f64::NAN, "nan"),
            (f64::from(0.1f32), "0.100000001"),
        ];
        for (value, expected) in cases {
            assert_eq!(General::<9>(value).to_string(), expected);
        }
    }
}
