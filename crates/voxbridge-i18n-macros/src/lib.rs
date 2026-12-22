//! Les macros de `voxbridge-i18n`. Aucun texte de l'interface n'est dans le
//! code : chaque langue a son fichier dans `voxbridge-i18n/lang/`, lu à la
//! compilation. Un repère inconnu, un texte absent d'une langue ou des
//! variables différentes de l'anglais ne compilent pas.

mod catalog;
mod expand;
#[cfg(test)]
mod tests;
mod ui;

/// Interne : appelée par `voxbridge_i18n::tr!`, qui lui donne son `$crate`.
#[proc_macro]
pub fn tr_in(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    finish(expand::current(input.into()))
}

/// Interne : appelée par `voxbridge_i18n::tr_all!`.
#[proc_macro]
pub fn tr_all_in(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    finish(expand::all(input.into()))
}

/// Interne : `Ui` et les noms des langues, tirés des catalogues. Une fois,
/// dans `voxbridge-i18n`.
#[proc_macro]
pub fn define_ui(_: proc_macro::TokenStream) -> proc_macro::TokenStream {
    finish(ui::define())
}

fn finish(result: syn::Result<proc_macro2::TokenStream>) -> proc_macro::TokenStream {
    result.unwrap_or_else(syn::Error::into_compile_error).into()
}
