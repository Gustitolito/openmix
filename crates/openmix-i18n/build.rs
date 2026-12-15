#![forbid(unsafe_code)]

#[path = "src/catalog_validation.rs"]
mod catalog_validation;
#[path = "src/template.rs"]
mod template;

use std::fmt::Write as _;
use std::path::PathBuf;
use std::{env, fs};

use catalog_validation::{Catalog, parse_catalog, validate_translation};

const LOCALES: [(&str, &str); 3] = [("En", "en"), ("PtBr", "pt-BR"), ("Es", "es")];

fn main() {
    let catalogs = LOCALES.map(|(_, tag)| {
        let path = format!("locales/{tag}.json");
        println!("cargo:rerun-if-changed={path}");
        let source = fs::read_to_string(&path).unwrap_or_else(|error| panic!("{path}: {error}"));
        parse_catalog(&source).unwrap_or_else(|error| panic!("i18n_completeness: {path}: {error}"))
    });
    for ((_, tag), catalog) in LOCALES.iter().zip(&catalogs).skip(1) {
        validate_translation(&catalogs[0], catalog)
            .unwrap_or_else(|error| panic!("i18n_completeness: locales/{tag}.json: {error}"));
    }

    let path = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo supplies OUT_DIR"));
    fs::write(path.join("catalog.rs"), generate_catalog(&catalogs))
        .expect("write generated catalog");
}

fn generate_catalog(catalogs: &[Catalog; 3]) -> String {
    let variants: Vec<_> = catalogs[0]
        .keys()
        .map(|key| (key, variant_name(key)))
        .collect();
    let mut code = String::from(
        "/// A message key present in every locale.\n\
         #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]\n\
         pub enum Message {\n",
    );
    for (_, variant) in &variants {
        writeln!(code, "    {variant},").unwrap();
    }
    code.push_str("}\nimpl Message {\n    /// All message keys, sorted by catalog key.\n");
    writeln!(code, "    pub const ALL: &'static [Self] = &[").unwrap();
    for (_, variant) in &variants {
        writeln!(code, "        Self::{variant},").unwrap();
    }
    code.push_str(
        "    ];\n    /// The key used in the JSON catalogs.\n    #[must_use]\n\
             pub const fn key(self) -> &'static str {\n        CATALOG[self as usize].0\n    }\n\
             const fn translations(self) -> [&'static str; 3] {\n\
                 CATALOG[self as usize].1\n    }\n}\n\
         const CATALOG: &[(&str, [&str; 3])] = &[\n",
    );
    for (key, _) in &variants {
        let [en, pt_br, es] = catalogs.each_ref().map(|catalog| &catalog[*key]);
        writeln!(code, "    ({key:?}, [{en:?}, {pt_br:?}, {es:?}]),").unwrap();
    }
    code.push_str(
        " ];\nimpl Locale {\n\
             /// Validated flat JSON catalog for consumers outside the Rust interface.\n\
             #[must_use]\n    pub const fn catalog_json(self) -> &'static str {\n\
                 match self {\n",
    );
    // Both interfaces must use the same snapshot, even if a locale changes mid-build.
    for ((variant, _), catalog) in LOCALES.into_iter().zip(catalogs) {
        let json = serde_json::to_string(catalog).expect("serialize validated strings");
        writeln!(code, "            Self::{variant} => {json:?},").unwrap();
    }
    code.push_str("        }\n    }\n}\n");
    code
}

fn variant_name(key: &str) -> String {
    let (first, rest) = key.split_at(1);
    format!("{}{rest}", first.to_ascii_uppercase())
}
