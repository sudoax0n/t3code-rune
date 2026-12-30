//! Validation shared by secret provider settings and chat.

pub fn account_problem(account: &str) -> Option<&'static str> {
    if account.is_empty() {
        return Some("Enter the 1Password account.");
    }
    let first = account.starts_with(|letter: char| letter.is_ascii_alphanumeric());
    let rest = |letter: char| letter.is_ascii_alphanumeric() || "._-".contains(letter);
    let fits = first && account.chars().all(rest);
    (!fits)
        .then_some("1Password account must be a shorthand, sign-in address, or ID with no spaces.")
}

/// Whether a text names a 1Password field: `op://vault/item/field`, with an optional section.
pub fn is_reference(text: &str) -> bool {
    let Some(rest) = text.strip_prefix("op://").filter(|_| text.len() <= 1024) else {
        return false;
    };
    let (path, query) =
        rest.split_once('?').map_or((rest, None), |(path, query)| (path, Some(query)));
    let name = |part: &str| {
        let letter = |letter: char| letter.is_ascii_alphanumeric() || " ._-".contains(letter);
        !part.is_empty() && part.trim() == part && part.chars().all(letter)
    };
    let query_fits = query.is_none_or(|query| {
        query.split_once('=').is_some_and(|(key, value)| {
            let key_letter = |letter: char| letter.is_ascii_lowercase() || letter == '-';
            let value_letter =
                |letter: char| letter.is_ascii_alphanumeric() || "_-".contains(letter);
            !key.is_empty()
                && !value.is_empty()
                && key.chars().all(key_letter)
                && value.chars().all(value_letter)
        })
    });
    let parts: Vec<_> = path.split('/').collect();
    matches!(parts.len(), 3 | 4) && parts.into_iter().all(name) && query_fits
}
