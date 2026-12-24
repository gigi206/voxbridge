// Les quatre créations qui lisent un modèle sur le disque. Sur un fichier
// abîmé, sherpa-onnx ou onnxruntime lèvent une exception C++ qui, en arrivant
// dans Rust, arrête tout le programme. Elle est attrapée ici : la création
// rend un pointeur nul, comme pour tout autre refus.
//
// Les types ne sont que transmis : leur déclaration suffit.

struct SherpaOnnxOnlineRecognizerConfig;
struct SherpaOnnxOnlineRecognizer;
struct SherpaOnnxVadModelConfig;
struct SherpaOnnxVoiceActivityDetector;
struct SherpaOnnxOfflineTtsConfig;
struct SherpaOnnxOfflineTts;
struct SherpaOnnxSpeakerEmbeddingExtractorConfig;
struct SherpaOnnxSpeakerEmbeddingExtractor;

extern "C" {

const SherpaOnnxOnlineRecognizer* SherpaOnnxCreateOnlineRecognizer(
    const SherpaOnnxOnlineRecognizerConfig* config);
const SherpaOnnxVoiceActivityDetector* SherpaOnnxCreateVoiceActivityDetector(
    const SherpaOnnxVadModelConfig* config, float buffer_size_in_seconds);
const SherpaOnnxOfflineTts* SherpaOnnxCreateOfflineTts(
    const SherpaOnnxOfflineTtsConfig* config);
const SherpaOnnxSpeakerEmbeddingExtractor* SherpaOnnxCreateSpeakerEmbeddingExtractor(
    const SherpaOnnxSpeakerEmbeddingExtractorConfig* config);

const SherpaOnnxOnlineRecognizer* VoxbridgeCreateOnlineRecognizer(
    const SherpaOnnxOnlineRecognizerConfig* config) {
  try {
    return SherpaOnnxCreateOnlineRecognizer(config);
  } catch (...) {
    return nullptr;
  }
}

const SherpaOnnxVoiceActivityDetector* VoxbridgeCreateVoiceActivityDetector(
    const SherpaOnnxVadModelConfig* config, float buffer_size_in_seconds) {
  try {
    return SherpaOnnxCreateVoiceActivityDetector(config, buffer_size_in_seconds);
  } catch (...) {
    return nullptr;
  }
}

const SherpaOnnxOfflineTts* VoxbridgeCreateOfflineTts(
    const SherpaOnnxOfflineTtsConfig* config) {
  try {
    return SherpaOnnxCreateOfflineTts(config);
  } catch (...) {
    return nullptr;
  }
}

const SherpaOnnxSpeakerEmbeddingExtractor* VoxbridgeCreateSpeakerEmbeddingExtractor(
    const SherpaOnnxSpeakerEmbeddingExtractorConfig* config) {
  try {
    return SherpaOnnxCreateSpeakerEmbeddingExtractor(config);
  } catch (...) {
    return nullptr;
  }
}

}  // extern "C"
