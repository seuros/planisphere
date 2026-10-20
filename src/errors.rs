use std::error::Error;

/// `outer: cause: root cause`. thiserror wrappers keep the cause in `source()`, so plain
/// `Display` would log only the outermost layer ("db error", "loading WMS style …").
pub fn chain(error: &dyn Error) -> String {
    let mut out = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        let text = cause.to_string();
        if !out.ends_with(&text) {
            out.push_str(": ");
            out.push_str(&text);
        }
        source = cause.source();
    }
    out
}

#[cfg(test)]
mod tests;
