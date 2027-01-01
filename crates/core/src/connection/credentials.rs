/// Hides the user name and the password of a connection string.
pub fn mask_credentials(url: &str) -> String {
    mask_value(&mask_value(url, "UID="), "PWD=")
}

/// Masks what follows each `key`. A value in braces can contain anything, so everything up to the end of the line goes.
fn mask_value(url: &str, key: &str) -> String {
    let mut masked = String::with_capacity(url.len());
    let mut rest = url;
    while let Some(start) = find_ignore_ascii_case(rest, key) {
        let value = &rest[start + key.len()..];
        let length = if value.starts_with('{') {
            value.find(['\n', '\r']).unwrap_or(value.len())
        } else {
            value.find(';').unwrap_or(value.len())
        };
        if length == 0 {
            masked.push_str(&rest[..start + key.len()]);
        } else {
            masked.push_str(&rest[..start]);
            masked.push_str(key);
            masked.push_str("***");
        }
        rest = &value[length..];
    }
    masked.push_str(rest);
    masked
}

fn find_ignore_ascii_case(text: &str, key: &str) -> Option<usize> {
    text.as_bytes()
        .windows(key.len())
        .position(|window| window.eq_ignore_ascii_case(key.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_credentials() {
        let cases = [
            ("Driver=x;uid=foo;Pwd=bar", "Driver=x;UID=***;PWD=***"),
            ("UID=foo;PWD=bar;Server=y;", "UID=***;PWD=***;Server=y;"),
            ("PWD={a;b};Server=y", "PWD=***"),
            ("UID={a;PWD=b", "UID=***"),
            ("UID=;PWD=b", "UID=;PWD=***"),
            ("PWD=a;PWD=b", "PWD=***;PWD=***"),
            ("Server=\u{e9};PWD=\u{e9}", "Server=\u{e9};PWD=***"),
            ("Driver=x", "Driver=x"),
            ("", ""),
        ];
        for (url, expected) in cases {
            assert_eq!(mask_credentials(url), expected, "{url}");
        }
    }
}
