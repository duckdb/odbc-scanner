/// Formats a number like `%f` of C.
pub fn fixed(value: f64) -> String {
    if value.is_finite() {
        format!("{value:.6}")
    } else {
        general(value, 6)
    }
}

/// Formats a number like `%.{precision}g` of C.
pub fn general(value: f64, precision: usize) -> String {
    if !value.is_finite() {
        return if value.is_nan() {
            if value.is_sign_negative() { "-nan" } else { "nan" }.to_owned()
        } else {
            value.to_string()
        };
    }
    if value == 0.0 {
        return if value.is_sign_negative() { "-0" } else { "0" }.to_owned();
    }

    // The exponent after rounding to `precision` digits decides about the notation.
    let scientific = format!("{value:.*e}", precision - 1);
    let (mantissa, exponent) = scientific.split_once('e').expect("`e` formatting has an exponent");
    let exponent: i32 = exponent.parse().expect("`e` formatting has an integer exponent");
    if exponent < -4 || exponent >= precision as i32 {
        let sign = if exponent < 0 { '-' } else { '+' };
        return format!("{}e{sign}{:02}", trim_fraction(mantissa), exponent.abs());
    }
    let decimals = (precision as i32 - 1 - exponent) as usize;
    trim_fraction(&format!("{value:.decimals$}")).to_owned()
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
    fn formats_like_c() {
        let cases = [
            (0.1, 17, "0.10000000000000001"),
            (0.5, 17, "0.5"),
            (100.0, 17, "100"),
            (1e16, 17, "10000000000000000"),
            (1e17, 17, "1e+17"),
            (1.5e300, 17, "1.5000000000000001e+300"),
            (1e-5, 9, "1e-05"),
            (0.0001, 9, "0.0001"),
            (-123.456, 9, "-123.456"),
            (999_999_999.6, 9, "1e+09"),
            (0.0, 9, "0"),
            (-0.0, 9, "-0"),
            (f64::INFINITY, 9, "inf"),
            (f64::NEG_INFINITY, 9, "-inf"),
            (f64::NAN, 9, "nan"),
        ];
        for (value, precision, expected) in cases {
            assert_eq!(general(value, precision), expected);
        }
        assert_eq!(general(f64::from(0.1f32), 9), "0.100000001");
        assert_eq!(fixed(1.5), "1.500000");
        assert_eq!(fixed(f64::NAN), "nan");
    }
}
