// Phonèmes d'un texte, pour les voix Piper : sherpa-onnx n'embarque plus
// espeak-ng ni piper-phonemize depuis la 2.0 et attend des phonèmes tout faits.
// L'appel est celui que faisait la 1.13.8, avec ses propres bibliothèques.

#include <algorithm>
#include <cstdint>
#include <map>
#include <memory>
#include <mutex>
#include <string>
#include <vector>

// Déclarations reprises de `phonemize.hpp` (piper-phonemize, commit f3ff95a,
// celui de sherpa-onnx 1.13.8 ; licence MIT, Copyright (c) 2023 Michael Hansen)
// et de `speak_lib.h` (espeak-ng).
namespace piper {

typedef char32_t Phoneme;
typedef std::map<Phoneme, std::vector<Phoneme>> PhonemeMap;

struct eSpeakPhonemeConfig {
  std::string voice = "en-us";
  Phoneme period = U'.';
  Phoneme comma = U',';
  Phoneme question = U'?';
  Phoneme exclamation = U'!';
  Phoneme colon = U':';
  Phoneme semicolon = U';';
  Phoneme space = U' ';
  bool keepLanguageFlags = false;
  std::shared_ptr<PhonemeMap> phonemeMap;
};

void phonemize_eSpeak(std::string text, eSpeakPhonemeConfig& config,
                      std::vector<std::vector<Phoneme>>& phonemes);

}  // namespace piper

extern "C" {

int espeak_Initialize(int output, int buflength, const char* path, int options);

// Les phonèmes de `text`, un zéro après chaque phrase ; `len` en reçoit le
// nombre. Nul si espeak-ng refuse `data_dir` ou `voice`. À rendre par
// `VoxbridgeFreePhonemes`.
int32_t* VoxbridgePhonemes(const char* data_dir, const char* voice,
                           const char* text, int32_t* len) {
  const int kSynchronous = 2;       // AUDIO_OUTPUT_SYNCHRONOUS
  const int kDontExit = 0x8000;     // espeakINITIALIZE_DONT_EXIT
  const int kSampleRate = 22050;    // rendu par une ouverture réussie
  // espeak-ng n'a qu'un état, commun à tout le programme.
  static std::mutex mutex;
  static bool ready = false;
  try {
    std::lock_guard<std::mutex> lock(mutex);
    ready = ready ||
            espeak_Initialize(kSynchronous, 0, data_dir, kDontExit) == kSampleRate;
    if (!ready) {
      return nullptr;
    }
    piper::eSpeakPhonemeConfig config;
    config.voice = voice;
    std::vector<std::vector<piper::Phoneme>> sentences;
    piper::phonemize_eSpeak(text, config, sentences);

    std::vector<int32_t> flat;
    for (const auto& sentence : sentences) {
      flat.insert(flat.end(), sentence.begin(), sentence.end());
      flat.push_back(0);
    }
    auto* out = new int32_t[flat.size()];
    std::copy(flat.begin(), flat.end(), out);
    *len = static_cast<int32_t>(flat.size());
    return out;
  } catch (...) {
    return nullptr;
  }
}

void VoxbridgeFreePhonemes(int32_t* phonemes) { delete[] phonemes; }

}  // extern "C"
