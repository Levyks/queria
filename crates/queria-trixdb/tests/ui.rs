//! Mistakes that must not compile, and what the compiler says about them. After a change
//! in the wording: `TRYBUILD=overwrite cargo test -p queria-trixdb --test ui`.

#[test]
fn mistakes() {
    trybuild::TestCases::new().compile_fail("tests/ui/*.rs");
}
