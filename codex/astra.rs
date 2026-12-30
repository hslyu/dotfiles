//! Shared by the launcher and the patched TUI so both agree on the newest Astra.
pub fn version(slug: &str) -> Option<Vec<u32>> {
    let mut parts = slug
        .strip_prefix("gpt-")?
        .strip_suffix("-astra")?
        .split('.')
        .map(str::parse)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    while parts.last() == Some(&0) {
        parts.pop();
    }
    Some(parts)
}

#[test]
fn orders_numeric_astra_versions_only() {
    assert!(version("gpt-6.10-astra") > version("gpt-6.3-astra"));
    assert_eq!(version("gpt-6-astra"), version("gpt-6.0-astra"));
    assert_eq!(version("gpt-6.2-sol"), None);
    assert_eq!(version("gpt-auto-astra"), None);
}
