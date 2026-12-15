// The single-source-of-truth language table: a language is identified by its `langNNNN` id, and its
// display name / ident / extension come from `langspec::SPECS` — so renaming is a one-row edit.
use easy_lang_frontends::langspec;
use easy_lang_frontends::plugin::Language;

#[test]
fn spec_table_resolves_by_id_ident_ext_and_display() {
    let s = langspec::spec("lang0002").expect("lang0002 spec");
    assert_eq!(s.display, "Ruven");
    assert_eq!(s.ident, "ruven");
    assert_eq!(s.ext, "rvn");
    // resolve accepts id, ident, and display name alike.
    assert_eq!(langspec::resolve("lang0002").unwrap().ident, "ruven");
    assert_eq!(langspec::resolve("lang0002").unwrap().id, "lang0002");
    assert_eq!(langspec::resolve("Ruven").unwrap().id, "lang0002");
    assert_eq!(langspec::by_ext("rvn").unwrap().id, "lang0002");
}

#[test]
fn plugin_metadata_comes_from_table() {
    let p: Box<dyn Language> = easy_lang_frontends::langspec::spec("lang0002")
        .map(|_| easy_lang_frontends::lang0002::plugin())
        .unwrap();
    assert_eq!(p.id(), "lang0002");
    assert_eq!(p.display(), "Ruven");   // from the table, not hard-coded in the impl
    assert_eq!(p.ident(), "ruven");
    assert_eq!(p.ext(), "rvn");
}
