//! The optional templates for the name and the description of a stream (#1382). Placeholders
//! only, no logic. Pure.

/// Longest name and description template, and the longest text either one renders.
pub const MAX_NAME_TEMPLATE: usize = 200;
pub const MAX_DESCRIPTION_TEMPLATE: usize = 2000;

/// The placeholders a template can hold.
pub const PLACEHOLDERS: [&str; 13] = [
    "indexer",
    "resolution",
    "quality",
    "size",
    "age",
    "group",
    "hdr",
    "codec",
    "audio",
    "languages",
    "state",
    "score",
    "release",
];

/// A piece of one template line: text, or the name between braces.
enum Part<'a> {
    Text(&'a str),
    Placeholder(&'a str),
}

/// A `{word}` is a placeholder; any other brace is text.
fn parts(line: &str) -> Vec<Part<'_>> {
    let mut out = Vec::new();
    let mut text_from = 0;
    let mut at = 0;
    while let Some(open) = line[at..].find('{').map(|i| at + i) {
        let rest = &line[open + 1..];
        let word = rest
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(rest.len());
        if word > 0 && rest[word..].starts_with('}') {
            out.push(Part::Text(&line[text_from..open]));
            out.push(Part::Placeholder(&rest[..word]));
            text_from = open + word + 2;
            at = text_from;
        } else {
            at = open + 1;
        }
    }
    out.push(Part::Text(&line[text_from..]));
    out
}

/// Whether the template can be saved: says why it cannot.
pub fn check(template: &str, max: usize) -> Result<(), String> {
    if template.chars().count() > max {
        return Err(format!("at most {max} characters"));
    }
    let unknown = template.lines().flat_map(parts).find_map(|p| match p {
        Part::Placeholder(name) if !PLACEHOLDERS.contains(&name) => Some(name.to_owned()),
        _ => None,
    });
    match unknown {
        Some(name) => Err(format!("unknown placeholder {{{name}}}")),
        None => Ok(()),
    }
}

/// `template` with `value` of each placeholder filled in, at most `max` characters. A line
/// whose placeholders are all empty is left out.
#[must_use]
pub fn render(template: &str, max: usize, value: impl Fn(&str) -> String) -> String {
    let lines: Vec<String> = template
        .lines()
        .filter_map(|line| {
            let mut out = String::new();
            let mut any = false;
            let mut filled = false;
            for part in parts(line) {
                match part {
                    Part::Text(text) => out.push_str(text),
                    Part::Placeholder(name) => {
                        let value = value(name);
                        any = true;
                        filled |= !value.is_empty();
                        out.push_str(&value);
                    }
                }
            }
            (!any || filled).then_some(out)
        })
        .collect();
    lines.join("\n").chars().take(max).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(name: &str) -> String {
        match name {
            "indexer" => "one".to_owned(),
            "size" => "2 GB".to_owned(),
            _ => String::new(),
        }
    }

    #[test]
    fn placeholders_are_filled_and_empty_lines_left_out() {
        let text = render(
            "{indexer} · {hdr}\n💬 {languages}\n{audio} {codec}\nfixed { text }\n{size}",
            100,
            value,
        );
        assert_eq!(text, "one · \nfixed { text }\n2 GB");
        assert_eq!(render("{hdr}", 100, value), "");
        assert_eq!(render("{indexer}{indexer}", 4, value), "oneo");
    }

    #[test]
    fn unknown_placeholders_and_long_templates_are_refused() {
        assert_eq!(check("{release} {score}\n{ } {a b} {", 100), Ok(()));
        assert_eq!(
            check("{indexer}\n{nope}", 100),
            Err("unknown placeholder {nope}".to_owned())
        );
        assert!(check("abc", 2).is_err());
    }
}
