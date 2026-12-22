//! Ce que devient `tr!` : un `match` sur la langue en service, qui ne calcule
//! que son texte.

use std::collections::BTreeSet;

use proc_macro2::{Ident, Span, TokenStream, TokenTree};
use quote::quote;
use syn::parse::Parser;
use syn::punctuated::Punctuated;
use syn::{Expr, Lit, LitStr, Token};

use crate::catalog::{self, EXTRA};

/// Un texte écrit sur place.
pub enum Text {
    Lit(LitStr),
    /// `format!(lit, …)` ; `args` garde sa virgule de tête.
    Format {
        lit: LitStr,
        args: TokenStream,
    },
}

impl Text {
    pub fn lit(&self) -> &LitStr {
        match self {
            Self::Lit(lit) | Self::Format { lit, .. } => lit,
        }
    }

    fn parse(expr: &Expr) -> syn::Result<Self> {
        match expr {
            Expr::Group(group) => return Self::parse(&group.expr),
            Expr::Lit(syn::ExprLit {
                lit: Lit::Str(lit), ..
            }) => return Ok(Self::Lit(lit.clone())),
            Expr::Macro(call) if call.mac.path.is_ident("format") => {
                let mut tokens = call.mac.tokens.clone().into_iter();
                if let Some(first) = tokens.next() {
                    return Ok(Self::Format {
                        lit: syn::parse2(first.into())?,
                        args: tokens.collect(),
                    });
                }
            }
            _ => {}
        }
        Err(syn::Error::new_spanned(
            expr,
            "tr! attend une chaîne littérale ou un format!(\"…\", …)",
        ))
    }
}

/// Les trois textes d'un `tr!`.
pub fn texts(input: TokenStream) -> syn::Result<[Expr; 3]> {
    let span = input.clone();
    let list = Punctuated::<Expr, Token![,]>::parse_terminated.parse2(input)?;
    <[Expr; 3]>::try_from(list.into_iter().collect::<Vec<_>>()).map_err(|_| {
        syn::Error::new_spanned(span, "tr! attend trois textes : français, anglais, chinois")
    })
}

/// La clé d'un `tr!` dans les catalogues : ses textes français et anglais.
pub fn key(fr: &Expr, en: &Expr) -> syn::Result<(Text, Text)> {
    Ok((Text::parse(fr)?, Text::parse(en)?))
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

pub fn expand(input: TokenStream) -> syn::Result<TokenStream> {
    let mut tokens = input.into_iter();
    // Le `$crate` de l'appelant, jusqu'à la première virgule.
    let krate: TokenStream = tokens
        .by_ref()
        .take_while(|t| !matches!(t, TokenTree::Punct(p) if p.as_char() == ','))
        .collect();
    let [fr, en, zh] = texts(tokens.collect())?;
    let (fr_text, en_text) = key(&fr, &en)?;
    let mut others = TokenStream::new();
    for &(variant, code) in EXTRA {
        let english = en_text.lit();
        let fail = |message: String| syn::Error::new(english.span(), message);
        let translated = catalog::load(code)
            .map_err(fail)?
            .get(&(fr_text.lit().value(), english.value()))
            .cloned()
            .ok_or_else(|| {
                fail(format!(
                    "traduction « {code} » manquante : fr = {:?}, en = {:?} (lang/{code}.toml)",
                    fr_text.lit().value(),
                    english.value()
                ))
            })?;
        // La position de l'anglais : `{nom}` capture les variables de l'appelant.
        let lit = LitStr::new(&translated, english.span());
        let value = match &en_text {
            Text::Lit(_) => quote!(#lit),
            Text::Format { args, .. } => {
                let (ours, theirs) = (placeholders(&translated), placeholders(&english.value()));
                if ours != theirs {
                    return Err(fail(format!(
                        "traduction « {code} » : variables {ours:?}, l'anglais a {theirs:?} ({translated:?})"
                    )));
                }
                quote!(::std::format!(#lit #args))
            }
        };
        let variant = Ident::new(variant, Span::call_site());
        others.extend(quote!(#krate::Ui::#variant => #value,));
    }
    Ok(quote! {
        match #krate::ui() {
            #krate::Ui::Fr => #fr,
            #krate::Ui::En => #en,
            #krate::Ui::Zh => #zh,
            #others
        }
    })
}
