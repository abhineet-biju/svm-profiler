//! Self-contained browser view of a profile.

use crate::profile::Profile;

/// Render an offline HTML report with the profile data embedded in the file.
pub fn html(profile: &Profile) -> anyhow::Result<String> {
    // A script element's raw text ends at </script>, even when its type is
    // application/json. Escape markup inside program-controlled strings.
    let data = serde_json::to_string(profile)?
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026");
    Ok(include_str!("view.html").replacen("{{PROFILE_JSON}}", &data, 1))
}

#[cfg(test)]
mod tests {
    use crate::{fixture::Fixture, profile::profile};
    use std::path::Path;

    #[test]
    fn preserve_markup_inside_the_json_record() -> anyhow::Result<()> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/fixtures");
        let fixture = Fixture::load(&dir.join("create-ata.json"))?;
        let mut report = profile(&fixture, &dir)?;
        report.name = "report </script> & <program>".to_owned();
        let page = super::html(&report)?;
        let raw = page
            .split_once(r#"<script id="data" type="application/json">"#)
            .expect("report has a data element")
            .1
            .split_once("</script>")
            .expect("data element is closed")
            .0;
        assert!(!raw.contains('<'));
        let data: serde_json::Value = serde_json::from_str(raw)?;
        assert_eq!(data["name"], report.name);
        assert_eq!(data["transaction_cu"], report.transaction_cu);
        Ok(())
    }
}
