//! Clé API Gemini : variable d'environnement `GEMINI_API_KEY` (le trousseau
//! système viendra avec l'interface graphique).

pub fn gemini_api_key() -> Option<String> {
    std::env::var("GEMINI_API_KEY")
        .ok()
        .filter(|k| !k.trim().is_empty())
}
