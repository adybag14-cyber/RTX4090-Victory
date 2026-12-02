/// The title wraps its compute entry as
/// CS_PedStandardSkinning_<variant>_<eight hexadecimal digits>_Wrapped.
/// Reject other entries, signs and padded numbers. The captured book
/// contains one compute pipeline apiece for variants 0 through 12.
pub(super) fn standard_variant(name: &str) -> Option<u8> {
    let body = name.strip_prefix("CS_PedStandardSkinning_")?.strip_suffix("_Wrapped")?;
    let (variant, signature) = body.split_once('_')?;
    if signature.len() != 8 || !signature.bytes().all(|b| b.is_ascii_hexdigit())
        || (variant.len() > 1 && variant.starts_with('0')) || !variant.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    variant.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_only_the_wrapped_numbered_standard_entry() {
        for i in [0, 9, 12, 13, 255] {
            assert_eq!(standard_variant(&format!("CS_PedStandardSkinning_{i}_15f19d85_Wrapped")), Some(i));
        }
        for name in [
            "CS_PedStandardSkinning__15f19d85_Wrapped",
            "CS_PedStandardSkinning_012_15f19d85_Wrapped",
            "CS_PedStandardSkinning_+12_15f19d85_Wrapped",
            "CS_PedStandardSkinning_256_15f19d85_Wrapped",
            "CS_PedStandardSkinning_12_15f19d8Z_Wrapped",
            "CS_PedStandardSkinning_12_15f19d85",
            "CS_PedStandardSkinning_12_15f19d85_Wrapped_Extra",
            "PS_PedStandardSkinning_12_15f19d85_Wrapped",
            "CS_PedStandardSkinningExtra_12_15f19d85_Wrapped",
        ] {
            assert_eq!(standard_variant(name), None, "{name}");
        }
    }
}
