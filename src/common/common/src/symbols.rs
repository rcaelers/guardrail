//! Browser uploads override shared release symbols only within their product.
//! Keep the lookup and upload layouts identical, including the case of the module.
pub fn product_prefix(product: &str) -> Option<String> {
    (!product.is_empty()
        && product
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-')))
    .then(|| format!("symbols/by-product/{product}"))
}

pub fn product_path(product: &str, module: &str, debug_id: &str) -> Option<String> {
    if module.is_empty()
        || module.len() > 256
        || module == "."
        || module.contains("..")
        || !module
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".-_+".contains(&c))
        || debug_id.is_empty()
        || debug_id.len() > 64
        || !debug_id.bytes().all(|c| c.is_ascii_hexdigit())
    {
        return None;
    }
    let prefix = product_prefix(product)?;
    Some(format!("{prefix}/{module}/{}.sym", debug_id.to_ascii_uppercase()))
}
