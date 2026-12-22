//! Les catalogues face aux sources : chaque entrée sert à un `tr!`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use proc_macro2::{Delimiter, TokenStream, TokenTree};

use crate::catalog::{self, EXTRA};
use crate::expand::{self, Text};

#[test]
fn every_tr_has_a_key_and_every_entry_is_used() {
    let mut keys = HashSet::new();
    for path in sources(&Path::new(env!("CARGO_MANIFEST_DIR")).join("..")) {
        let text = std::fs::read_to_string(&path).unwrap();
        let tokens: TokenStream = text.parse().unwrap_or_else(|e| panic!("{path:?} : {e}"));
        calls(tokens, &mut |arguments| {
            let [fr, en, _] = expand::texts(arguments).unwrap_or_else(|e| panic!("{path:?} : {e}"));
            let (fr, en) = expand::key(&fr, &en).unwrap_or_else(|e| panic!("{path:?} : {e}"));
            let value = |text: Text| text.lit().value();
            keys.insert((value(fr), value(en)));
        });
    }
    assert!(keys.len() > 1000, "{} textes trouvés", keys.len());
    for &(_, code) in EXTRA {
        let catalog = catalog::load(code).unwrap();
        let unused: Vec<_> = catalog.keys().filter(|k| !keys.contains(*k)).collect();
        assert!(
            unused.is_empty(),
            "lang/{code}.toml, entrées sans emploi : {unused:#?}"
        );
    }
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

/// Les arguments de chaque `tr!(…)`, où qu'il soit écrit (aussi à
/// l'intérieur d'une autre macro).
fn calls(tokens: TokenStream, found: &mut impl FnMut(TokenStream)) {
    let tokens: Vec<TokenTree> = tokens.into_iter().collect();
    for (i, token) in tokens.iter().enumerate() {
        let TokenTree::Group(group) = token else {
            continue;
        };
        let after_tr = i >= 2
            && matches!(&tokens[i - 2], TokenTree::Ident(name) if name == "tr")
            && matches!(&tokens[i - 1], TokenTree::Punct(p) if p.as_char() == '!');
        if after_tr && group.delimiter() == Delimiter::Parenthesis {
            found(group.stream());
        }
        calls(group.stream(), found);
    }
}
