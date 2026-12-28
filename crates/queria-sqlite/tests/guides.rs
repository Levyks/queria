//! The Rust in the README and in `docs` compiles. A block marked `rust,ignore` is left out: it is
//! for another database, or a whole program.

use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;

/// What the samples can use without saying where it comes from.
const BEFORE: &str = "#![allow(unused, clippy::all)]
use jiff::civil::Date;
use queria_sqlite::prelude::*;

#[path = \"ROOT/docs/library/src/schema.rs\"]
mod schema;
use schema::*;

#[derive(Clone, Copy, Debug, PartialEq, SqlEnum)]
#[sql(rename_all = \"lowercase\")]
pub enum LoanState {
    Out,
    Returned,
    Lost,
}

fn main() {}
";
const VARIABLES: &str = "db: &Db, id: i64, name: String, title: Option<&str>, copies: i64, \
                         only_free: bool, titles: Vec<String>, ids: Vec<i64>, today: Date";

#[test]
fn samples_compile() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    // Windows puts `\\?\` in front, which `#[path]` doesn't take.
    let shown = root.to_str().unwrap().trim_start_matches(r"\\?\").replace('\\', "/");
    let mut files: Vec<_> = std::fs::read_dir(root.join("docs"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|e| e == "md"))
        .collect();
    files.push(root.join("README.md"));
    files.sort();

    let mut program = BEFORE.replace("ROOT", &shown);
    let mut count = 0;
    for file in &files {
        let name = file.file_stem().unwrap().to_str().unwrap().replace('-', "_").to_lowercase();
        let text = std::fs::read_to_string(file).unwrap().replace("\r\n", "\n");
        let mut lines = text.lines().enumerate();
        while let Some((number, line)) = lines.next() {
            if line != "```rust" {
                continue;
            }
            count += 1;
            let code = lines.by_ref().map(|(_, line)| line).take_while(|line| *line != "```");
            let code = code.collect::<Vec<_>>().join("\n");
            let place = format!("{name}_line_{}", number + 1);
            // The macro's modules can't be inside a function.
            let _ = if code.contains("#[table") || code.contains("mod ") {
                writeln!(program, "mod {place} {{\nuse super::*;\n{code}\n}}")
            } else {
                let values = VARIABLES;
                writeln!(
                    program,
                    "mod {place} {{\nuse super::*;\n#[queries]\nfn sample({values}) -> Result<()> {{\n{code}\n;\nOk(())\n}}\n}}"
                )
            };
        }
    }
    assert!(count > 30, "only {count} samples were found");

    let project = Path::new(env!("CARGO_TARGET_TMPDIR")).join("guides");
    std::fs::create_dir_all(project.join("src")).unwrap();
    let manifest = format!(
        "[package]\nname = \"guides\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\
         [dependencies]\nqueria-sqlite = {{ path = \"{shown}/crates/queria-sqlite\" }}\n\
         jiff = {{ version = \"1\", default-features = false, features = [\"std\"] }}\n\
         uuid = \"1\"\nserde_json = \"1\"\n[workspace]\n"
    );
    std::fs::write(project.join("Cargo.toml"), manifest).unwrap();
    std::fs::write(project.join("src/main.rs"), program).unwrap();
    // The versions that everything else is tested with, which are on this computer.
    std::fs::copy(root.join("Cargo.lock"), project.join("Cargo.lock")).unwrap();
    let output = Command::new(env!("CARGO"))
        .args(["check", "--quiet", "--offline", "--color=never", "--target-dir"])
        .arg(project.join("target"))
        .current_dir(&project)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
}
