//! Les catalogues entre eux et face aux sources.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use proc_macro2::{Delimiter, TokenStream, TokenTree};

use crate::catalog::{self, REFERENCE};
use crate::expand::{anonymous, placeholders};

#[test]
fn every_catalog_has_the_texts_and_names_of_the_english_one() {
    let languages = catalog::load().unwrap();
    let english = languages.iter().find(|l| l.code == REFERENCE).unwrap();
    let keys = |map: &std::collections::BTreeMap<String, String>| -> BTreeSet<String> {
        map.keys().cloned().collect()
    };
    for language in languages.iter() {
        let code = &language.code;
        assert_eq!(keys(&language.texts), keys(&english.texts), "{code}.toml");
        assert_eq!(
            keys(&language.languages),
            keys(&english.languages),
            "{code}.langues.toml"
        );
        // Un ordre imposé place chaque langue de parole, une fois.
        for (list, codes) in &language.orders {
            let unique: BTreeSet<_> = codes.iter().collect();
            assert_eq!(unique.len(), codes.len(), "{code} [order] {list}");
            assert!(
                codes.iter().all(|c| language.languages.contains_key(c)),
                "{code} [order] {list}"
            );
        }
    }
}

#[test]
fn variables_are_read_as_format_reads_them() {
    let read = |text| placeholders(text).into_iter().collect::<Vec<_>>();
    assert_eq!(read("{} et {nom}, {{pas}} {v:.1}"), ["0:", "nom:", "v:.1"]);
    assert_eq!((anonymous("{} puis {}"), anonymous("{n} : {}")), (2, 1));
}

#[test]
fn every_text_of_the_catalogs_is_used() {
    let mut used = BTreeSet::new();
    for path in sources(&Path::new(env!("CARGO_MANIFEST_DIR")).join("..")) {
        let text = std::fs::read_to_string(&path).unwrap();
        let tokens: TokenStream = text.parse().unwrap_or_else(|e| panic!("{path:?} : {e}"));
        keys_of(tokens, &mut used);
    }
    assert!(used.len() > 1000, "{} repères trouvés", used.len());
    let languages = catalog::load().unwrap();
    let english = languages.iter().find(|l| l.code == REFERENCE).unwrap();
    let unused: Vec<_> = english
        .texts
        .keys()
        .filter(|k| !used.contains(*k))
        .collect();
    assert!(unused.is_empty(), "textes sans emploi : {unused:#?}");
}

/// En français, rien ne sépare « : » ou un guillemet de son mot ; un texte
/// écrit dans un fichier garde l'espace du clavier.
#[test]
fn french_punctuation_stays_with_its_word() {
    let read = |code: &str| {
        let texts = "[meta]\nname = \"x\"\nrank = 1\ndecimal = \",\"\n\
                     [i18n]\ncolon = \" : \"\n\
                     [page]\ntext = \"Dit : « oui » ; 3 : 4 ? Non !\"\n";
        catalog::parse(code, texts, "[languages]\n").unwrap().texts
    };
    let french = read("fr");
    assert_eq!(
        french["page.text"],
        "Dit\u{a0}: «\u{a0}oui\u{a0}»\u{a0}; 3\u{a0}: 4\u{a0}? Non\u{a0}!"
    );
    assert_eq!(french["i18n.colon"], " : ");
    assert_eq!(read("en")["page.text"], "Dit : « oui » ; 3 : 4 ? Non !");
}

/// Les `.rs` des `src/` de l'espace de travail.
fn sources(crates: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut folders: Vec<PathBuf> = std::fs::read_dir(crates)
        .unwrap()
        .map(|entry| entry.unwrap().path().join("src"))
        .filter(|src| src.is_dir())
        .collect();
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                found.push(path);
            }
        }
    }
    found
}

/// Les repères de chaque `tr!` et `tr_all!`, où qu'ils soient écrits (aussi à
/// l'intérieur d'une autre macro).
fn keys_of(tokens: TokenStream, used: &mut BTreeSet<String>) {
    let tokens: Vec<TokenTree> = tokens.into_iter().collect();
    for (i, token) in tokens.iter().enumerate() {
        let TokenTree::Group(group) = token else {
            continue;
        };
        let after_tr = i >= 2
            && matches!(&tokens[i - 2], TokenTree::Ident(name) if name == "tr" || name == "tr_all")
            && matches!(&tokens[i - 1], TokenTree::Punct(p) if p.as_char() == '!');
        if after_tr
            && group.delimiter() == Delimiter::Parenthesis
            && let Some(first) = group.stream().into_iter().next()
            && let Ok(key) = syn::parse2::<syn::LitStr>(first.into())
        {
            used.insert(key.value());
        }
        keys_of(group.stream(), used);
    }
}
