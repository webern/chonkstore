//! What lock files and listings have in common: a header comment line, then one line per entry,
//! with fields separated by one space and the path last, so that a path may hold spaces.

use crate::error::{Result, error};

/// The lines of `bytes` after `header`, each with its line number counted from 1.
///
/// `header` includes its newline. The text must be UTF-8 and end with a newline.
pub(crate) fn body_lines<'a>(bytes: &'a [u8], header: &str) -> Result<Vec<(usize, &'a str)>> {
    let text = std::str::from_utf8(bytes)
        .map_err(|error| error!(InvalidInput, source = error, "it is not UTF-8"))?;
    let Some(body) = text.strip_prefix(header) else {
        return Err(error!(
            InvalidInput,
            "its first line is not {:?}",
            header.trim_end()
        ));
    };
    if body.is_empty() {
        return Ok(Vec::new());
    }
    let Some(body) = body.strip_suffix('\n') else {
        return Err(error!(InvalidInput, "it does not end with a newline"));
    };
    Ok(body
        .split('\n')
        .enumerate()
        .map(|(index, line)| (index + 2, line))
        .collect())
}

/// Splits off the field before the first space, and what follows that space. `name` is what the
/// field after the space is called in the error.
pub(crate) fn split_field<'a>(line: &'a str, name: &str) -> Result<(&'a str, &'a str)> {
    line.split_once(' ')
        .ok_or_else(|| error!(InvalidInput, "it ends before its {name}"))
}

/// A count of bytes or files, in decimal with no sign and no leading zero. `name` is what the
/// count is called in the error.
pub(crate) fn parse_count(field: &str, name: &str) -> Result<u64> {
    let canonical = !field.is_empty()
        && field.bytes().all(|byte| byte.is_ascii_digit())
        && (field == "0" || !field.starts_with('0'));
    if !canonical {
        return Err(error!(
            InvalidInput,
            "its {name} {field:?} is not a plain decimal number"
        ));
    }
    field.parse::<u64>().map_err(|error| {
        error!(
            InvalidInput,
            source = error,
            "its {name} {field:?} is too large"
        )
    })
}

#[cfg(test)]
mod test {
    use anyhow::Result;

    use super::{body_lines, parse_count};

    #[test]
    fn body_lines_are_the_lines_after_the_header() -> Result<()> {
        let lines = body_lines(b"# h\n", "# h\n")?;
        assert!(lines.is_empty(), "{lines:?}");
        assert_eq!(
            body_lines(b"# h\na\nb c\n", "# h\n")?,
            [(2, "a"), (3, "b c")]
        );
        assert!(body_lines(b"# h\na", "# h\n").is_err());
        assert!(body_lines(b"# x\na\n", "# h\n").is_err());
        assert!(body_lines(b"", "# h\n").is_err());
        assert!(body_lines(b"# h\n\xff\n", "# h\n").is_err());
        Ok(())
    }

    #[test]
    fn counts_have_one_spelling() -> Result<()> {
        assert_eq!(parse_count("0", "bytes")?, 0);
        assert_eq!(parse_count("53", "bytes")?, 53);
        for bad in [
            "",
            "07",
            "+7",
            "-1",
            "1.0",
            " 1",
            "1e3",
            "99999999999999999999",
        ] {
            assert!(parse_count(bad, "bytes").is_err(), "{bad:?} was accepted");
        }
        Ok(())
    }
}
