//! Generated code goes through the adapter, so an application needs no other dependency.
//! The adapter is the dependency whose name starts with `queria-`.

use std::collections::BTreeSet;

use proc_macro2::{Span, TokenStream};
use quote::quote;

/// The path of the adapter's module for generated code.
pub fn runtime() -> syn::Result<TokenStream> {
    let error = |message: String| syn::Error::new(Span::call_site(), message);
    let folder = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
    let path = std::path::Path::new(&folder).join("Cargo.toml");
    let manifest = std::fs::read_to_string(&path)
        .map_err(|e| error(format!("can't read {}: {e}", path.display())))?;
    let package = std::env::var("CARGO_PKG_NAME").unwrap_or_default();
    let name = match find(&manifest) {
        Ok(name) => name,
        // The adapter's own tests and examples. An application may have such a name too,
        // but it depends on an adapter.
        Err(_) if is_adapter(&package) => package,
        Err(message) => return Err(error(message)),
    };
    let path: syn::Path = syn::parse_str(&format!("::{}", name.replace('-', "_")))?;
    Ok(quote!(#path::__private))
}

fn is_adapter(name: &str) -> bool {
    name.starts_with("queria-")
        && !matches!(name, "queria-macros" | "queria-mysql-dialect" | "queria-cli")
}

fn find(manifest: &str) -> Result<String, String> {
    let mut found = BTreeSet::new();
    let mut section = "";
    for line in manifest.lines().map(str::trim) {
        if let Some(header) = line.strip_prefix('[') {
            section = header.trim_start_matches('[').split(']').next().unwrap_or_default().trim();
            // `[dependencies.queria-trixdb]`
            if let Some((table, name)) = section.rsplit_once('.')
                && table.ends_with("dependencies")
                && is_adapter(name)
            {
                found.insert(name.to_owned());
            }
        } else if section == "package.metadata.queria" {
            if let Some(value) = line.strip_prefix("adapter").map(str::trim_start) {
                let name = value.trim_start_matches('=').split('"').nth(1).unwrap_or_default();
                return Ok(name.to_owned());
            }
        } else if section.ends_with("dependencies") {
            let name = line.split(['=', '.', ' ']).next().unwrap_or_default().trim_matches('"');
            if is_adapter(name) {
                found.insert(name.to_owned());
            }
        }
    }
    let mut names = found.into_iter();
    match (names.next(), names.next()) {
        (Some(name), None) => Ok(name),
        (None, _) => {
            Err("add an adapter such as `queria-trixdb` to Cargo.toml, or name the crate \
             that contains it with `[package.metadata.queria] adapter = \"...\"`"
                .to_owned())
        }
        (Some(a), Some(b)) => Err(format!(
            "Cargo.toml has the adapters `{a}` and `{b}`; choose one with \
             `[package.metadata.queria] adapter = \"{a}\"`"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::find;

    #[test]
    fn finds_the_adapter() {
        let ok = |manifest: &str| find(manifest).unwrap();
        assert_eq!(
            ok("[dependencies]\nserde = \"1\"\nqueria-trixdb = { path = \"x\" }"),
            "queria-trixdb"
        );
        assert_eq!(ok("[dependencies]\nqueria-trixdb.workspace = true"), "queria-trixdb");
        assert_eq!(ok("[dependencies.queria-mysql]\nversion = \"1\""), "queria-mysql");
        assert_eq!(ok("[target.'cfg(unix)'.dependencies]\nqueria-mysql = \"1\""), "queria-mysql");
        let both = "[dependencies]\nqueria-a = \"1\"\nqueria-b = \"1\"\n";
        assert!(find(both).unwrap_err().contains("choose one"));
        assert_eq!(ok(&format!("{both}[package.metadata.queria]\nadapter = \"my-db\"")), "my-db");
        assert!(find("[dependencies]\nqueria-macros = \"1\"").is_err());
    }
}
