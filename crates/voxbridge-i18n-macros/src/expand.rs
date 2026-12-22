//! Ce que devient `tr!` : un `match` sur la langue en service, qui ne calcule
//! que son texte.

use std::collections::BTreeSet;

use proc_macro2::{Ident, Span, TokenStream, TokenTree};
use quote::quote;
use syn::LitStr;

use crate::catalog::{self, Language, REFERENCE};

/// Un appel : le `$crate` de l'appelant, le repère, et les arguments du
/// `format!` (avec leur virgule de tête).
struct Call {
    krate: TokenStream,
    key: LitStr,
    args: TokenStream,
}

fn call(input: TokenStream) -> syn::Result<Call> {
    let mut tokens = input.into_iter();
    // Le `$crate`, jusqu'à la première virgule.
    let krate = tokens
        .by_ref()
        .take_while(|t| !matches!(t, TokenTree::Punct(p) if p.as_char() == ','))
        .collect();
    let key = match tokens.next() {
        Some(first) => syn::parse2(first.into())?,
        None => {
            return Err(syn::Error::new(
                Span::call_site(),
                "un repère « page.nom » est attendu",
            ));
        }
    };
    Ok(Call {
        krate,
        key,
        args: tokens.collect(),
    })
}

/// Le texte de `key` dans `language`.
fn text<'a>(language: &'a Language, key: &LitStr) -> syn::Result<&'a String> {
    language.texts.get(&key.value()).ok_or_else(|| {
        syn::Error::new(
            key.span(),
            format!(
                "texte « {} » absent de voxbridge-i18n/lang/{}.toml",
                key.value(),
                language.code
            ),
        )
    })
}

/// Nombre de variables sans nom : « {} », « {:.1} ».
pub fn anonymous(text: &str) -> usize {
    placeholders(text)
        .iter()
        .filter(|p| p.starts_with(|c: char| c.is_ascii_digit()))
        .count()
}

/// Les variables d'un texte de `format!`, avec leur mise en forme ; `{}` vaut
/// son rang.
pub fn placeholders(text: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut next = 0;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
            }
            '{' => {
                let inside: String = chars.by_ref().take_while(|&c| c != '}').collect();
                let (name, spec) = inside.split_once(':').unwrap_or((&inside, ""));
                let name = if name.is_empty() {
                    next += 1;
                    (next - 1).to_string()
                } else {
                    name.to_owned()
                };
                found.insert(format!("{name}:{spec}"));
            }
            _ => {}
        }
    }
    found
}

/// L'anglais de `key`, et s'il passe par `format!`.
fn reference<'a>(
    languages: &'a [Language],
    key: &LitStr,
    has_args: bool,
) -> syn::Result<(&'a String, bool)> {
    let english = languages
        .iter()
        .find(|l| l.code == REFERENCE)
        .ok_or_else(|| syn::Error::new(key.span(), "pas de catalogue anglais"))?;
    let text = text(english, key)?;
    Ok((text, has_args || text.contains(['{', '}'])))
}

/// `tr!("page.nom", …)` : le texte de la langue en service.
pub fn current(input: TokenStream) -> syn::Result<TokenStream> {
    let Call { krate, key, args } = call(input)?;
    let languages = catalog::load().map_err(|e| syn::Error::new(key.span(), e))?;
    // Au-delà de la virgule qui suit le repère.
    let has_args = args.clone().into_iter().nth(1).is_some();
    let (english, formatted) = reference(&languages, &key, has_args)?;
    let ours = placeholders(english);
    if anonymous(english) > 1 {
        return Err(syn::Error::new(
            key.span(),
            format!(
                "« {} » : plusieurs {{}} ; les nommer, une traduction peut changer leur ordre",
                key.value()
            ),
        ));
    }
    let mut arms = TokenStream::new();
    for language in languages.iter() {
        let translated = text(language, &key)?;
        // Aussi pour un texte sans variable : « {x} » s'afficherait tel quel.
        let theirs = placeholders(translated);
        if theirs != ours || (!formatted && translated.contains(['{', '}'])) {
            return Err(syn::Error::new(
                key.span(),
                format!(
                    "« {} », lang/{}.toml : variables {theirs:?}, l'anglais a {ours:?}",
                    key.value(),
                    language.code
                ),
            ));
        }
        // La position du repère : `{nom}` capture les variables de l'appelant.
        let lit = LitStr::new(translated, key.span());
        let value = if formatted {
            quote!(::std::format!(#lit #args))
        } else {
            quote!(#lit)
        };
        let variant = Ident::new(&language.variant(), Span::call_site());
        arms.extend(quote!(#krate::Ui::#variant => #value,));
    }
    Ok(quote!(match #krate::ui() { #arms }))
}

/// `tr_all!("page.nom")` : le texte dans toutes les langues, dans l'ordre de
/// `Ui::ALL`.
pub fn all(input: TokenStream) -> syn::Result<TokenStream> {
    let Call { key, args, .. } = call(input)?;
    let languages = catalog::load().map_err(|e| syn::Error::new(key.span(), e))?;
    let (_, formatted) = reference(&languages, &key, !args.is_empty())?;
    if formatted {
        return Err(syn::Error::new(
            key.span(),
            "tr_all! ne prend que des textes sans variable",
        ));
    }
    let texts = languages
        .iter()
        .map(|l| Ok(LitStr::new(text(l, &key)?, key.span())))
        .collect::<syn::Result<Vec<_>>>()?;
    Ok(quote!([#(#texts),*]))
}
