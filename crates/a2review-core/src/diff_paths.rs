//! File identities from the actual unified diff shown to a reviewer.

use std::collections::BTreeSet;

pub(crate) fn reviewed_paths(diff: &str) -> BTreeSet<String> {
    // GhClient's display cutoff may divide a file header in the middle.
    // Do not let a partial final line add a path to the reviewed set.
    let diff = diff
        .rsplit_once("\n\n... [diff truncated at ")
        .map(|(prefix, _)| prefix)
        .unwrap_or(diff);
    let mut files = BTreeSet::new();
    for line in diff.split_inclusive('\n') {
        let Some(header) = line
            .strip_suffix('\n')
            .and_then(|line| line.strip_prefix("diff --git "))
        else {
            continue;
        };
        if let Some((old, new)) = header_paths(header) {
            files.insert(old);
            files.insert(new);
        }
    }
    files
}

fn header_paths(header: &str) -> Option<(String, String)> {
    if header.len() > 8 * 1024 {
        return None;
    }
    if header.starts_with('"') {
        let (left, rest) = quoted(header)?;
        let right = decode(rest.strip_prefix(' ')?)?;
        return path_pair(left, right);
    }

    // Git need not quote filenames containing spaces. Consider these
    // candidates only if there is one unambiguous pair; do not guess a
    // boundary based on whether two names happen to be the same.
    let mut found = None;
    for (index, _) in header
        .match_indices(" b/")
        .chain(header.match_indices(" \"b/"))
    {
        let left = &header[..index];
        let right = &header[index + 1..];
        let Some(pair) = decode(left)
            .zip(decode(right))
            .and_then(|(left, right)| path_pair(left, right))
        else {
            continue;
        };
        if found.replace(pair).is_some() {
            return None;
        }
    }
    found
}

fn path_pair(a: String, b: String) -> Option<(String, String)> {
    let a = a.strip_prefix("a/")?;
    let b = b.strip_prefix("b/")?;
    if ![a, b].into_iter().all(|p| {
        !p.split('/').any(|part| matches!(part, "" | "." | ".."))
            && !p.chars().any(|c| {
                c.is_control()
                    || matches!(
                        c,
                        '\\' | '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                    )
            })
    }) {
        return None;
    }
    Some((a.into(), b.into()))
}

fn decode(path: &str) -> Option<String> {
    if path.starts_with('"') {
        let (path, rest) = quoted(path)?;
        rest.is_empty().then_some(path)
    } else if path.contains('"') {
        None
    } else {
        Some(path.to_owned())
    }
}

// Git core.quotePath represents non-ASCII bytes as up to three octal
// digits (exactly three for generated patch paths). Accept only literal
// escaped quote/backslash and octal bytes, then require valid UTF-8.
fn quoted(input: &str) -> Option<(String, &str)> {
    let input = input.strip_prefix('"')?;
    let bytes = input.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => return String::from_utf8(out).ok().map(|p| (p, &input[i + 1..])),
            b'\\' => {
                i += 1;
                match *bytes.get(i)? {
                    b'"' | b'\\' => out.push(bytes[i]),
                    b'0'..=b'3' => {
                        let digits = bytes.get(i..i + 3)?;
                        if !digits.iter().all(|v| (b'0'..=b'7').contains(v)) {
                            return None;
                        }
                        out.push(
                            (digits[0] - b'0') * 64 + (digits[1] - b'0') * 8 + (digits[2] - b'0'),
                        );
                        i += 2;
                    }
                    _ => return None,
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_match_normal_git_headers_and_unicode_spaced_names() {
        let patch = concat!(
            "diff --git a/README.md b/README.md\n",
            "diff --git a/notes first.txt b/notes first.txt\n",
            "diff --git \"a/src/\\303\\251.rs\" \"b/src/\\303\\251.rs\"\n",
            "diff --git a/old.txt b/new file.txt\n",
        );
        assert_eq!(
            reviewed_paths(patch),
            [
                "README.md",
                "new file.txt",
                "notes first.txt",
                "old.txt",
                "src/é.rs"
            ]
            .into_iter()
            .map(str::to_owned)
            .collect()
        );
    }

    #[test]
    fn ignores_unreviewed_or_indeterminate_file_names() {
        let patch = concat!(
            "diff --git a/safe.txt b/safe.txt\n",
            "+diff --git a/note.txt b/note.txt\n",
            "diff --git a/left b/sub b/right\n",
            "diff --git a/foo b/foo b/foo b/foo\n",
            "diff --git a/./odd.txt b/./odd.txt\n",
            "diff --git a/part b/pa\n\n... [diff truncated at 80 chars]",
        );
        assert_eq!(
            reviewed_paths(patch),
            BTreeSet::from(["safe.txt".to_string()])
        );
    }
}
