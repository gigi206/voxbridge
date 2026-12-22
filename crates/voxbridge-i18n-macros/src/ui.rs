//! `Ui`, les langues de l'interface, et les noms des langues de parole : tout
//! vient des catalogues.

use std::collections::BTreeMap;

use proc_macro2::{Ident, Span, TokenStream};
use quote::quote;

use crate::catalog;

pub fn define() -> syn::Result<TokenStream> {
    let languages = catalog::load().map_err(|e| syn::Error::new(Span::call_site(), e))?;
    let count = languages.len();
    let variants: Vec<Ident> = languages
        .iter()
        .map(|l| Ident::new(&l.variant(), Span::call_site()))
        .collect();
    let codes = languages.iter().map(|l| &l.code);
    let names = languages.iter().map(|l| &l.name);
    let decimals = languages.iter().map(|l| &l.decimal);
    let fonts = languages.iter().map(|l| match &l.cjk {
        Some((face, language)) => quote!(::core::option::Option::Some((#face, #language))),
        None => quote!(::core::option::Option::None),
    });
    let arm = |variant: &Ident, names: &BTreeMap<String, String>| {
        let (codes, names): (Vec<_>, Vec<_>) = names.iter().unzip();
        quote!(Ui::#variant => match code { #(#codes => #names,)* _ => return None },)
    };
    let spoken = languages
        .iter()
        .zip(&variants)
        .map(|(language, variant)| arm(variant, &language.languages));
    let translated = languages.iter().zip(&variants).map(|(language, variant)| {
        // Les noms de la parole, sauf ceux que la traduction dit autrement.
        let mut names = language.languages.clone();
        names.extend(language.translated.clone());
        arm(variant, &names)
    });
    let orders = languages
        .iter()
        .zip(&variants)
        .flat_map(|(language, variant)| {
            language
                .orders
                .iter()
                .map(move |(list, codes)| quote!((Ui::#variant, #list) => &[#(#codes),*],))
        });
    Ok(quote! {
        /// Langue de l'interface (une par catalogue de `lang/`).
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum Ui {
            #(#variants),*
        }

        impl Ui {
            /// Toutes les langues, dans l'ordre de la liste des Réglages.
            pub const ALL: [Self; #count] = [#(Self::#variants),*];

            /// Étiquette : celle du système, celle des réglages, et celle que
            /// reçoivent les processus enfants (bulle, superposition).
            pub fn tag(self) -> &'static str {
                match self {
                    #(Self::#variants => #codes,)*
                }
            }

            /// Nom de la langue dans cette langue.
            pub fn native_name(self) -> &'static str {
                match self {
                    #(Self::#variants => #names,)*
                }
            }

            /// Séparateur décimal.
            pub fn decimal(self) -> &'static str {
                match self {
                    #(Self::#variants => #decimals,)*
                }
            }

            /// Police d'Asie de l'Est qu'il lui faut : face de la collection
            /// et langue pour fontconfig.
            pub fn cjk(self) -> Option<(u32, &'static str)> {
                match self {
                    #(Self::#variants => #fonts,)*
                }
            }
        }

        /// Nom, en `lang`, de la langue `code` dans la liste de la parole.
        pub fn spoken_name(lang: Ui, code: &str) -> Option<&'static str> {
            Some(match lang {
                #(#spoken)*
            })
        }

        /// Nom, en `lang`, de la langue `code` dans la liste de la
        /// traduction.
        pub fn translated_name(lang: Ui, code: &str) -> Option<&'static str> {
            Some(match lang {
                #(#translated)*
            })
        }

        /// Ordre imposé des codes de la liste `list` (« translated » ou
        /// « spoken ») en `lang` ; `None` : ordre alphabétique.
        pub fn language_order(lang: Ui, list: &str) -> Option<&'static [&'static str]> {
            Some(match (lang, list) {
                #(#orders)*
                _ => return None,
            })
        }
    })
}
