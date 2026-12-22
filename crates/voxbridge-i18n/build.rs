fn main() {
    // Un catalogue modifié refait ce crate, donc tous ceux qui s'en servent.
    println!("cargo::rerun-if-changed=lang");
}
