use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SmartTags(BTreeMap<String, Vec<String>>);

impl SmartTags {
    /// Returns the values recorded for a tag. A bare `@tag` yields a single empty string.
    pub fn get(&self, name: &str) -> Option<&[String]> {
        self.0.get(name).map(Vec::as_slice)
    }

    pub fn has(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }

    /// Every tag with its values, by name.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &[String])> {
        self.0
            .iter()
            .map(|(name, values)| (name.as_str(), values.as_slice()))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedComment {
    pub description: Option<String>,
    pub tags: SmartTags,
}

/// Splits a PostgreSQL comment into its `@tag value` lines and its description, as
/// PostGraphile does: tags are only read from the start of the comment, and the first line that
/// is not a tag starts the description, which runs to the end.
pub fn parse_comment(comment: Option<&str>) -> ParsedComment {
    let mut description: Option<Vec<&str>> = None;
    let mut tags: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for (i, line) in comment.unwrap_or_default().split('\n').enumerate() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if i == 0 && line.is_empty() {
            continue;
        }
        if let Some(lines) = &mut description {
            lines.push(line);
            continue;
        }
        match parse_tag(line) {
            Some((name, value)) => tags
                .entry(name.to_owned())
                .or_default()
                .push(value.trim().to_owned()),
            None => description = Some(vec![line]),
        }
    }

    let description = description.map(|lines| lines.join("\n").trim().to_owned());
    ParsedComment {
        description: description.filter(|d| !d.is_empty()),
        tags: SmartTags(tags),
    }
}

/// Parses `@name value`: optional leading blanks, a name starting with a letter, then the end
/// of the line or whitespace before the value.
fn parse_tag(line: &str) -> Option<(&str, &str)> {
    let rest = line.trim_start_matches([' ', '\t']).strip_prefix('@')?;
    if !rest.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return None;
    }
    let name_len = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(rest.len());
    let (name, value) = rest.split_at(name_len);
    if !value.is_empty() && !value.starts_with(char::is_whitespace) {
        return None;
    }
    Some((name, value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_description_from_tags() {
        let parsed = parse_comment(Some("@omit update\n@name people\nApplication users."));
        assert_eq!(parsed.description.as_deref(), Some("Application users."));
        assert_eq!(parsed.tags.get("omit"), Some(&["update".to_owned()][..]));
        assert_eq!(parsed.tags.get("name"), Some(&["people".to_owned()][..]));
    }

    #[test]
    fn tags_after_the_description_are_description() {
        let parsed = parse_comment(Some("Makes a URL slug.\n@name toSlug"));
        assert_eq!(
            parsed.description.as_deref(),
            Some("Makes a URL slug.\n@name toSlug")
        );
        assert_eq!(parsed.tags, SmartTags::default());
    }

    #[test]
    fn indented_tags_after_a_leading_newline() {
        let parsed = parse_comment(Some("\n  @interface mode:union\n  @name Application\n  "));
        assert!(parsed.description.is_none());
        assert_eq!(
            parsed.tags.get("interface"),
            Some(&["mode:union".to_owned()][..])
        );
        assert_eq!(
            parsed.tags.get("name"),
            Some(&["Application".to_owned()][..])
        );
    }

    #[test]
    fn bare_tag_has_empty_value_and_no_description() {
        let parsed = parse_comment(Some("@omit"));
        assert!(parsed.description.is_none());
        assert_eq!(parsed.tags.get("omit"), Some(&[String::new()][..]));
    }

    #[test]
    fn repeated_tags_keep_every_value() {
        let parsed = parse_comment(Some("@omit read\n@omit update"));
        assert_eq!(
            parsed.tags.get("omit"),
            Some(&["read".to_owned(), "update".to_owned()][..])
        );
    }

    #[test]
    fn at_sign_not_followed_by_a_name_stays_in_description() {
        let parsed = parse_comment(Some("Mail me@example.com\n@ spaced"));
        assert_eq!(
            parsed.description.as_deref(),
            Some("Mail me@example.com\n@ spaced")
        );
        assert_eq!(parsed.tags, SmartTags::default());
    }

    #[test]
    fn missing_comment_yields_nothing() {
        assert_eq!(parse_comment(None), ParsedComment::default());
    }
}
