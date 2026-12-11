//! A search's terms, split into the words it searches for and the field filters typed among them,
//! such as `tags:database` or `tags:"point in time"`.

/// A filter typed in a search's terms: `field:value` or `field:"value"`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct FieldFilter<'a> {
    pub field: &'a str,
    pub value: &'a str,
    /// Whether the value was quoted, which asks for it exactly: without typos or a prefix, and
    /// for a filterable field, as the field's whole value.
    pub exact: bool,
    /// Whether the filter ends the terms, so its last word matches as a prefix, as the last word
    /// of a search does.
    pub last: bool,
}

/// The words of `terms` that a search matches, and the filters on the fields that `is_field`
/// accepts. A `name:` of any other name, such as in `10:30` or a URL, is left as words.
pub(crate) fn parse<'a>(
    terms: &'a str,
    is_field: impl Fn(&str) -> bool,
) -> (String, Vec<FieldFilter<'a>>) {
    let mut words = String::new();
    let mut filters = Vec::new();
    let mut rest = terms.trim_start();
    let mut ended_by_filter = false;
    while !rest.is_empty() {
        let token_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let filter = rest.split_once(':').and_then(|(field, value)| {
            let named = !field.is_empty()
                && field.len() < token_end
                && field
                    .chars()
                    .all(|character| character.is_alphanumeric() || character == '_')
                && is_field(field);
            if !named {
                return None;
            }
            if let Some(quoted) = value.strip_prefix('"') {
                let (value, after) = quoted.split_once('"').unwrap_or((quoted, ""));
                let consumed = rest.len() - after.len();
                return Some((field, value, true, consumed));
            }
            let end = value.find(char::is_whitespace).unwrap_or(value.len());
            (end > 0).then(|| (field, &value[..end], false, field.len() + 1 + end))
        });
        let consumed = match filter {
            Some((field, value, exact, consumed)) => {
                filters.push(FieldFilter {
                    field,
                    value,
                    exact,
                    last: false,
                });
                ended_by_filter = true;
                consumed
            }
            None => {
                words.push_str(&rest[..token_end]);
                words.push(' ');
                ended_by_filter = false;
                token_end
            }
        };
        rest = rest[consumed..].trim_start();
    }
    if ended_by_filter && let Some(filter) = filters.last_mut() {
        filter.last = !filter.exact;
    }
    (words.trim_end().to_owned(), filters)
}
