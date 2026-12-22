//! La macro `tr!` de `voxbridge-i18n` : le français, l'anglais et le chinois
//! sont écrits sur place ; les autres langues sont lues à la compilation dans
//! `voxbridge-i18n/lang/`, avec le couple (français, anglais) pour clé. Une
//! traduction absente, ou dont les variables diffèrent de l'anglais, ne
//! compile pas.

mod catalog;
mod expand;
#[cfg(test)]
mod tests;

/// Interne : appelée par `voxbridge_i18n::tr!`, qui lui donne son `$crate`.
#[proc_macro]
pub fn tr_in(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    expand::expand(input.into())
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}
