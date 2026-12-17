//! sherpa-onnx FFI bindings — struct layouts matching v1.13.2
//!
//! Uses runtime dynamic loading (libloading) so the program can start
//! without the DLL, download it, then load it — full auto-setup.
//!
//! IMPORTANT: Struct layouts are matched to sherpa-onnx v1.13.2.
//! When upgrading sherpa-onnx, verify each struct against the new c-api.h.

use std::ffi::CString;
use std::path::Path;

// =============================================================================
// Opaque types
// =============================================================================

#[repr(C)]
pub struct SherpaOnnxOfflineRecognizer {
    _private: [u8; 0],
}

#[repr(C)]
pub struct SherpaOnnxOfflineStream {
    _private: [u8; 0],
}

#[repr(C)]
pub struct SherpaOnnxVoiceActivityDetector {
    _private: [u8; 0],
}

#[repr(C)]
pub struct SherpaOnnxOfflineTts {
    _private: [u8; 0],
}

#[repr(C)]
pub struct SherpaOnnxLinearResampler {
    _private: [u8; 0],
}

// =============================================================================
// Offline Recognizer structs (STT) — v1.13.2 exact match
// =============================================================================

#[repr(C)]
pub struct SherpaOnnxOfflineTransducerModelConfig {
    pub encoder: *const libc::c_char,
    pub decoder: *const libc::c_char,
    pub joiner: *const libc::c_char,
}

#[repr(C)]
pub struct SherpaOnnxOfflineParaformerModelConfig {
    pub model: *const libc::c_char,
}

#[repr(C)]
pub struct SherpaOnnxOfflineNemoEncDecCtcModelConfig {
    pub model: *const libc::c_char,
}

#[repr(C)]
pub struct SherpaOnnxOfflineWhisperModelConfig {
    pub encoder: *const libc::c_char,
    pub decoder: *const libc::c_char,
    pub language: *const libc::c_char,
    pub task: *const libc::c_char,
    pub tail_paddings: libc::c_int,
    pub enable_token_timestamps: libc::c_int,
    pub enable_segment_timestamps: libc::c_int,
}

#[repr(C)]
pub struct SherpaOnnxOfflineTdnnModelConfig {
    pub model: *const libc::c_char,
}

#[repr(C)]
pub struct SherpaOnnxOfflineSenseVoiceModelConfig {
    pub model: *const libc::c_char,
    pub language: *const libc::c_char,
    pub use_itn: libc::c_int,
}

#[repr(C)]
pub struct SherpaOnnxOfflineMoonshineModelConfig {
    pub preprocessor: *const libc::c_char,
    pub encoder: *const libc::c_char,
    pub uncached_decoder: *const libc::c_char,
    pub cached_decoder: *const libc::c_char,
    pub merged_decoder: *const libc::c_char,
}

#[repr(C)]
pub struct SherpaOnnxOfflineFireRedAsrModelConfig {
    pub encoder: *const libc::c_char,
    pub decoder: *const libc::c_char,
}

#[repr(C)]
pub struct SherpaOnnxOfflineDolphinModelConfig {
    pub model: *const libc::c_char,
}

#[repr(C)]
pub struct SherpaOnnxOfflineZipformerCtcModelConfig {
    pub model: *const libc::c_char,
}

#[repr(C)]
pub struct SherpaOnnxOfflineCanaryModelConfig {
    pub encoder: *const libc::c_char,
    pub decoder: *const libc::c_char,
    pub src_lang: *const libc::c_char,
    pub tgt_lang: *const libc::c_char,
    pub use_pnc: libc::c_int,
}

#[repr(C)]
pub struct SherpaOnnxOfflineWenetCtcModelConfig {
    pub model: *const libc::c_char,
}

#[repr(C)]
pub struct SherpaOnnxOfflineOmnilingualAsrCtcModelConfig {
    pub model: *const libc::c_char,
}

#[repr(C)]
pub struct SherpaOnnxOfflineMedAsrCtcModelConfig {
    pub model: *const libc::c_char,
}

#[repr(C)]
pub struct SherpaOnnxOfflineFunASRNanoModelConfig {
    pub encoder_adaptor: *const libc::c_char,
    pub llm: *const libc::c_char,
    pub embedding: *const libc::c_char,
    pub tokenizer: *const libc::c_char,
    pub system_prompt: *const libc::c_char,
    pub user_prompt: *const libc::c_char,
    pub max_new_tokens: libc::c_int,
    pub temperature: f32,
    pub top_p: f32,
    pub seed: libc::c_int,
    pub language: *const libc::c_char,
    pub itn: libc::c_int,
    pub hotwords: *const libc::c_char,
}

#[repr(C)]
pub struct SherpaOnnxOfflineFireRedAsrCtcModelConfig {
    pub model: *const libc::c_char,
}

#[repr(C)]
pub struct SherpaOnnxOfflineQwen3ASRModelConfig {
    pub conv_frontend: *const libc::c_char,
    pub encoder: *const libc::c_char,
    pub decoder: *const libc::c_char,
    pub tokenizer: *const libc::c_char,
    pub max_total_len: libc::c_int,
    pub max_new_tokens: libc::c_int,
    pub temperature: f32,
    pub top_p: f32,
    pub seed: libc::c_int,
    pub hotwords: *const libc::c_char,
}

#[repr(C)]
pub struct SherpaOnnxOfflineCohereTranscribeModelConfig {
    pub encoder: *const libc::c_char,
    pub decoder: *const libc::c_char,
    pub language: *const libc::c_char,
    pub use_punct: libc::c_int,
    pub use_itn: libc::c_int,
}

#[repr(C)]
pub struct SherpaOnnxHomophoneReplacerConfig {
    pub dict_dir: *const libc::c_char,
    pub lexicon: *const libc::c_char,
    pub rule_fsts: *const libc::c_char,
}

// v1.13.2: OfflineModelConfig — full field list
#[repr(C)]
pub struct SherpaOnnxOfflineModelConfig {
    pub transducer: SherpaOnnxOfflineTransducerModelConfig,
    pub paraformer: SherpaOnnxOfflineParaformerModelConfig,
    pub nemo_ctc: SherpaOnnxOfflineNemoEncDecCtcModelConfig,
    pub whisper: SherpaOnnxOfflineWhisperModelConfig,
    pub tdnn: SherpaOnnxOfflineTdnnModelConfig,
    pub tokens: *const libc::c_char,
    pub num_threads: libc::c_int,
    pub debug: libc::c_int,
    pub provider: *const libc::c_char,
    pub model_type: *const libc::c_char,
    pub modeling_unit: *const libc::c_char,
    pub bpe_vocab: *const libc::c_char,
    pub telespeech_ctc: *const libc::c_char,
    pub sense_voice: SherpaOnnxOfflineSenseVoiceModelConfig,
    pub moonshine: SherpaOnnxOfflineMoonshineModelConfig,
    pub fire_red_asr: SherpaOnnxOfflineFireRedAsrModelConfig,
    pub dolphin: SherpaOnnxOfflineDolphinModelConfig,
    pub zipformer_ctc: SherpaOnnxOfflineZipformerCtcModelConfig,
    pub canary: SherpaOnnxOfflineCanaryModelConfig,
    pub wenet_ctc: SherpaOnnxOfflineWenetCtcModelConfig,
    pub omnilingual: SherpaOnnxOfflineOmnilingualAsrCtcModelConfig,
    pub medasr: SherpaOnnxOfflineMedAsrCtcModelConfig,
    pub funasr_nano: SherpaOnnxOfflineFunASRNanoModelConfig,
    pub fire_red_asr_ctc: SherpaOnnxOfflineFireRedAsrCtcModelConfig,
    pub qwen3_asr: SherpaOnnxOfflineQwen3ASRModelConfig,
    pub cohere_transcribe: SherpaOnnxOfflineCohereTranscribeModelConfig,
}

#[repr(C)]
pub struct SherpaOnnxFeatureConfig {
    pub sample_rate: libc::c_int,
    pub feature_dim: libc::c_int,
}

#[repr(C)]
pub struct SherpaOnnxOfflineLMConfig {
    pub model: *const libc::c_char,
    pub scale: f32,
}

// v1.13.2: RecognizerConfig
#[repr(C)]
pub struct SherpaOnnxOfflineRecognizerConfig {
    pub feat_config: SherpaOnnxFeatureConfig,
    pub model_config: SherpaOnnxOfflineModelConfig,
    pub lm_config: SherpaOnnxOfflineLMConfig,
    pub decoding_method: *const libc::c_char,
    pub max_active_paths: libc::c_int,
    pub hotwords_file: *const libc::c_char,
    pub hotwords_score: f32,
    pub rule_fsts: *const libc::c_char,
    pub rule_fars: *const libc::c_char,
    pub blank_penalty: f32,
    pub hr: SherpaOnnxHomophoneReplacerConfig,
}

// v1.13.2: Result — extended with lang/emotion/event/etc.
#[repr(C)]
pub struct SherpaOnnxOfflineRecognizerResult {
    pub text: *const libc::c_char,
    pub timestamps: *mut f32,
    pub count: libc::c_int,
    pub tokens: *const libc::c_char,
    pub tokens_arr: *const *const libc::c_char,
    pub json: *const libc::c_char,
    pub lang: *const libc::c_char,
    pub emotion: *const libc::c_char,
    pub event: *const libc::c_char,
    pub durations: *mut f32,
    pub ys_log_probs: *mut f32,
    pub segment_timestamps: *const f32,
    pub segment_durations: *const f32,
    pub segment_texts: *const libc::c_char,
    pub segment_texts_arr: *const *const libc::c_char,
    pub segment_count: libc::c_int,
}

// =============================================================================
// Online (streaming) Recognizer structs (STT) — v1.13.2 exact match
// 语音 realtime：流式识别边说边出 partial。结构体布局对照
// sherpa-onnx v1.13.2 c-api.h 逐字段核对（与 Offline 同版本纪律）。
// =============================================================================

#[repr(C)]
pub struct SherpaOnnxOnlineTransducerModelConfig {
    pub encoder: *const libc::c_char,
    pub decoder: *const libc::c_char,
    pub joiner: *const libc::c_char,
}

#[repr(C)]
pub struct SherpaOnnxOnlineParaformerModelConfig {
    pub encoder: *const libc::c_char,
    pub decoder: *const libc::c_char,
}

#[repr(C)]
pub struct SherpaOnnxOnlineZipformer2CtcModelConfig {
    pub model: *const libc::c_char,
}

#[repr(C)]
pub struct SherpaOnnxOnlineNemoCtcModelConfig {
    pub model: *const libc::c_char,
}

#[repr(C)]
pub struct SherpaOnnxOnlineToneCtcModelConfig {
    pub model: *const libc::c_char,
}

// v1.13.2: OnlineModelConfig — full field list
#[repr(C)]
pub struct SherpaOnnxOnlineModelConfig {
    pub transducer: SherpaOnnxOnlineTransducerModelConfig,
    pub paraformer: SherpaOnnxOnlineParaformerModelConfig,
    pub zipformer2_ctc: SherpaOnnxOnlineZipformer2CtcModelConfig,
    pub tokens: *const libc::c_char,
    pub num_threads: libc::c_int,
    pub provider: *const libc::c_char,
    pub debug: libc::c_int,
    pub model_type: *const libc::c_char,
    pub modeling_unit: *const libc::c_char,
    pub bpe_vocab: *const libc::c_char,
    pub tokens_buf: *const libc::c_char,
    pub tokens_buf_size: libc::c_int,
    pub nemo_ctc: SherpaOnnxOnlineNemoCtcModelConfig,
    pub t_one_ctc: SherpaOnnxOnlineToneCtcModelConfig,
}

#[repr(C)]
pub struct SherpaOnnxOnlineCtcFstDecoderConfig {
    pub graph: *const libc::c_char,
    pub max_active: libc::c_int,
}

// v1.13.2: OnlineRecognizerConfig — full field list
#[repr(C)]
pub struct SherpaOnnxOnlineRecognizerConfig {
    pub feat_config: SherpaOnnxFeatureConfig,
    pub model_config: SherpaOnnxOnlineModelConfig,
    pub decoding_method: *const libc::c_char,
    pub max_active_paths: libc::c_int,
    pub enable_endpoint: libc::c_int,
    pub rule1_min_trailing_silence: f32,
    pub rule2_min_trailing_silence: f32,
    pub rule3_min_utterance_length: f32,
    pub hotwords_file: *const libc::c_char,
    pub hotwords_score: f32,
    pub ctc_fst_decoder_config: SherpaOnnxOnlineCtcFstDecoderConfig,
    pub rule_fsts: *const libc::c_char,
    pub rule_fars: *const libc::c_char,
    pub blank_penalty: f32,
    pub hotwords_buf: *const libc::c_char,
    pub hotwords_buf_size: libc::c_int,
    pub hr: SherpaOnnxHomophoneReplacerConfig,
}

// v1.13.2: OnlineRecognizerResult — full field list
#[repr(C)]
pub struct SherpaOnnxOnlineRecognizerResult {
    pub text: *const libc::c_char,
    pub tokens: *const libc::c_char,
    pub tokens_arr: *const *const libc::c_char,
    pub timestamps: *mut f32,
    pub count: libc::c_int,
    pub json: *const libc::c_char,
}

#[repr(C)]
pub struct SherpaOnnxOnlineRecognizer {
    _private: [u8; 0],
}

// =============================================================================
// VAD structs — v1.13.2
// =============================================================================

#[repr(C)]
pub struct SherpaOnnxSileroVadModelConfig {
    pub model: *const libc::c_char,
    pub threshold: f32,
    pub min_silence_duration: f32,
    pub min_speech_duration: f32,
    pub window_size: libc::c_int,
    pub max_speech_duration: f32,
}

#[repr(C)]
pub struct SherpaOnnxTenVadModelConfig {
    pub model: *const libc::c_char,
    pub threshold: f32,
    pub min_silence_duration: f32,
    pub min_speech_duration: f32,
    pub window_size: libc::c_int,
    pub max_speech_duration: f32,
}

#[repr(C)]
pub struct SherpaOnnxVadModelConfig {
    pub silero_vad: SherpaOnnxSileroVadModelConfig,
    pub sample_rate: libc::c_int,
    pub num_threads: libc::c_int,
    pub provider: *const libc::c_char,
    pub debug: libc::c_int,
    pub ten_vad: SherpaOnnxTenVadModelConfig,
}

#[repr(C)]
pub struct SherpaOnnxSpeechSegment {
    pub start: libc::c_int,
    pub samples: *mut f32,
    pub n: libc::c_int,
}

// =============================================================================
// Offline Punctuation structs
// =============================================================================

#[repr(C)]
pub struct SherpaOnnxOfflinePunctuationModelConfig {
    pub ct_transformer: *const libc::c_char,
    pub num_threads: libc::c_int,
    pub debug: libc::c_int,
    pub provider: *const libc::c_char,
}

#[repr(C)]
pub struct SherpaOnnxOfflinePunctuationConfig {
    pub model: SherpaOnnxOfflinePunctuationModelConfig,
}

#[repr(C)]
pub struct SherpaOnnxOfflinePunctuation {
    _private: [u8; 0],
}

// =============================================================================
// TTS structs — v1.13.2
// =============================================================================

#[repr(C)]
pub struct SherpaOnnxOfflineTtsVitsModelConfig {
    pub model: *const libc::c_char,
    pub lexicon: *const libc::c_char,
    pub tokens: *const libc::c_char,
    pub data_dir: *const libc::c_char,
    pub noise_scale: f32,
    pub noise_scale_w: f32,
    pub length_scale: f32,
    pub dict_dir: *const libc::c_char,
}

#[repr(C)]
pub struct SherpaOnnxOfflineTtsMatchaModelConfig {
    pub acoustic_model: *const libc::c_char,
    pub vocoder: *const libc::c_char,
    pub lexicon: *const libc::c_char,
    pub tokens: *const libc::c_char,
    pub data_dir: *const libc::c_char,
    pub noise_scale: f32,
    pub length_scale: f32,
    pub dict_dir: *const libc::c_char,
}

#[repr(C)]
pub struct SherpaOnnxOfflineTtsKokoroModelConfig {
    pub model: *const libc::c_char,
    pub voices: *const libc::c_char,
    pub tokens: *const libc::c_char,
    pub data_dir: *const libc::c_char,
    pub length_scale: f32,
    pub dict_dir: *const libc::c_char,
    pub lexicon: *const libc::c_char,
    pub lang: *const libc::c_char,
}

#[repr(C)]
pub struct SherpaOnnxOfflineTtsKittenModelConfig {
    pub model: *const libc::c_char,
    pub voices: *const libc::c_char,
    pub tokens: *const libc::c_char,
    pub data_dir: *const libc::c_char,
    pub length_scale: f32,
}

#[repr(C)]
pub struct SherpaOnnxOfflineTtsZipvoiceModelConfig {
    pub tokens: *const libc::c_char,
    pub encoder: *const libc::c_char,
    pub decoder: *const libc::c_char,
    pub vocoder: *const libc::c_char,
    pub data_dir: *const libc::c_char,
    pub lexicon: *const libc::c_char,
    pub feat_scale: f32,
    pub t_shift: f32,
    pub target_rms: f32,
    pub guidance_scale: f32,
}

#[repr(C)]
pub struct SherpaOnnxOfflineTtsPocketModelConfig {
    pub lm_flow: *const libc::c_char,
    pub lm_main: *const libc::c_char,
    pub encoder: *const libc::c_char,
    pub decoder: *const libc::c_char,
    pub text_conditioner: *const libc::c_char,
    pub vocab_json: *const libc::c_char,
    pub token_scores_json: *const libc::c_char,
    pub voice_embedding_cache_capacity: libc::c_int,
}

#[repr(C)]
pub struct SherpaOnnxOfflineTtsSupertonicModelConfig {
    pub duration_predictor: *const libc::c_char,
    pub text_encoder: *const libc::c_char,
    pub vector_estimator: *const libc::c_char,
    pub vocoder: *const libc::c_char,
    pub tts_json: *const libc::c_char,
    pub unicode_indexer: *const libc::c_char,
    pub voice_style: *const libc::c_char,
}

// v1.13.2: TtsModelConfig — full field list
#[repr(C)]
pub struct SherpaOnnxOfflineTtsModelConfig {
    pub vits: SherpaOnnxOfflineTtsVitsModelConfig,
    pub num_threads: libc::c_int,
    pub debug: libc::c_int,
    pub provider: *const libc::c_char,
    pub matcha: SherpaOnnxOfflineTtsMatchaModelConfig,
    pub kokoro: SherpaOnnxOfflineTtsKokoroModelConfig,
    pub kitten: SherpaOnnxOfflineTtsKittenModelConfig,
    pub zipvoice: SherpaOnnxOfflineTtsZipvoiceModelConfig,
    pub pocket: SherpaOnnxOfflineTtsPocketModelConfig,
    pub supertonic: SherpaOnnxOfflineTtsSupertonicModelConfig,
}

// v1.13.2: TtsConfig
#[repr(C)]
pub struct SherpaOnnxOfflineTtsConfig {
    pub model: SherpaOnnxOfflineTtsModelConfig,
    pub rule_fsts: *const libc::c_char,
    pub max_num_sentences: libc::c_int,
    pub rule_fars: *const libc::c_char,
    pub silence_scale: f32,
}

#[repr(C)]
pub struct SherpaOnnxGeneratedAudio {
    pub samples: *const f32,
    pub n: libc::c_int,
    pub sample_rate: libc::c_int,
}

// =============================================================================
// Speaker Embedding (Speaker Verification)
// =============================================================================

#[repr(C)]
pub struct SherpaOnnxSpeakerEmbeddingExtractor {
    _private: [u8; 0],
}

#[repr(C)]
pub struct SherpaOnnxSpeakerEmbeddingManager {
    _private: [u8; 0],
}

#[repr(C)]
pub struct SherpaOnnxOnlineStream {
    _private: [u8; 0],
}

#[repr(C)]
pub struct SherpaOnnxSpeakerEmbeddingExtractorConfig {
    pub model: *const libc::c_char,
    pub num_threads: libc::c_int,
    pub debug: libc::c_int,
    pub provider: *const libc::c_char,
}

// =============================================================================
// Wave I/O
// =============================================================================

#[repr(C)]
pub struct SherpaOnnxWave {
    pub samples: *mut f32,
    pub sample_rate: libc::c_int,
    pub num_samples: libc::c_int,
}

// =============================================================================
// Runtime dynamic loading via libloading
// =============================================================================

use libloading::Library;
#[cfg(target_os = "windows")]
use libloading::os::windows as win_lib;
use std::sync::OnceLock;

static SHERPA_LIB: OnceLock<Library> = OnceLock::new();

/// Load the sherpa-onnx DLL from the given path. Must be called before any sherpa function.
///
/// On Windows, uses LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR so that transitive
/// dependencies (onnxruntime.dll etc.) are resolved from the DLL's own
/// directory, not from the system PATH. Without this flag Windows would
/// load whatever onnxruntime.dll it finds first (e.g. from Python, Edge,
/// Office …), which is often too old for the Kokoro TTS model.
///
/// ⚠ 该 flag 只保护 `sherpa-onnx-c-api.dll` 自身这一次 LoadLibraryEx——它
/// **内部**再 `LoadLibrary("onnxruntime.dll")` 时走默认搜索序（应用目录 →
/// System32 → …），DLL_LOAD_DIR 不参与。实测（Win11）：System32
/// 内置 onnxruntime 1.17.1（WebView2/Edge 组件）抢先命中，sherpa-onnx
/// v1.13.2 请求 ORT API 24 被旧 ORT 拒绝，sherpa 不检查空指针 → 进程
/// ACCESS_VIOLATION（离线 STT 同崩）。故加载前先 `SetDllDirectory(dll 目录)`
/// 把自带运行库目录插进进程搜索序（应用目录 → SetDllDirectory 目录 →
/// System32），加载完恢复默认——DLL 已驻进程，后续同名解析命中已加载
/// 模块，恢复无副作用。
pub fn init(dll_path: &Path) -> anyhow::Result<()> {
    #[cfg(target_os = "windows")]
    {
        // 0x100 = LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR
        // 0x1000 = LOAD_LIBRARY_SEARCH_DEFAULT_DIRS
        const FLAGS: u32 = 0x100 | 0x1000;

        // 反劫持窗口：SetDllDirectory(dll 目录) → 加载 → SetDllDirectory(null)。
        // 窗口内其他线程的 DLL 解析也会带上本目录；目录内容仅 3 个语音运行库，
        // 无同名冲突面，可接受（MSDN 对依赖目录注入的标准做法）。
        unsafe {
            set_dll_directory(dll_path.parent());
        }
        let result = unsafe { win_lib::Library::load_with_flags(dll_path, FLAGS) };
        unsafe {
            set_dll_directory(None);
        }
        let lib =
            result.map_err(|e| anyhow::anyhow!("Failed to load {}: {}", dll_path.display(), e))?;
        SHERPA_LIB
            .set(lib.into())
            .map_err(|_| anyhow::anyhow!("sherpa-onnx already initialized"))?;
    }
    #[cfg(not(target_os = "windows"))]
    {
        let lib = unsafe { Library::new(dll_path) }
            .map_err(|e| anyhow::anyhow!("Failed to load {}: {}", dll_path.display(), e))?;
        SHERPA_LIB
            .set(lib)
            .map_err(|_| anyhow::anyhow!("sherpa-onnx already initialized"))?;
    }
    Ok(())
}

/// Check if sherpa-onnx has been initialized.
pub fn is_initialized() -> bool {
    SHERPA_LIB.get().is_some()
}

/// `SetDllDirectoryW` 薄封装（见 [`init`] 反劫持注释）：`Some(dir)` 注入目录、
/// `None` 恢复默认搜索序。
#[cfg(target_os = "windows")]
unsafe fn set_dll_directory(path: Option<&Path>) {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetDllDirectoryW(lp_path_name: *const u16);
    }
    let wide: Vec<u16> = match path {
        Some(p) => {
            use std::os::windows::ffi::OsStrExt;
            p.as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect()
        }
        None => Vec::new(),
    };
    let ptr = if wide.is_empty() {
        std::ptr::null()
    } else {
        wide.as_ptr()
    };
    unsafe { SetDllDirectoryW(ptr) };
}

/// Get a function pointer from the loaded library.
/// Panics if the library is not loaded or the symbol is not found.
unsafe fn get_fn<F>(name: &[u8]) -> libloading::Symbol<'static, F> {
    let lib = SHERPA_LIB.get().unwrap_or_else(|| {
        panic!(
            "sherpa-onnx not initialized (looking for {})",
            String::from_utf8_lossy(name)
        )
    });
    // We transmute the symbol lifetime to 'static because the Library is never dropped.
    // This is safe because SHERPA_LIB is a OnceLock and lives for the entire program.
    let sym: libloading::Symbol<'_, F> = unsafe {
        lib.get(name)
            .unwrap_or_else(|e| panic!("Symbol {} not found: {}", String::from_utf8_lossy(name), e))
    };
    unsafe { std::mem::transmute(sym) }
}

/// Get a raw function pointer from the loaded library (extern "C" ABI).
unsafe fn get_raw_fn<F>(name: &[u8]) -> libloading::Symbol<'static, F> {
    let lib = SHERPA_LIB.get().unwrap_or_else(|| {
        panic!(
            "sherpa-onnx not initialized (looking for {})",
            String::from_utf8_lossy(name)
        )
    });
    let sym: libloading::Symbol<'_, F> = unsafe {
        lib.get(name)
            .unwrap_or_else(|e| panic!("Symbol {} not found: {}", String::from_utf8_lossy(name), e))
    };
    unsafe { std::mem::transmute(sym) }
}

// =============================================================================
// Runtime-loaded function wrappers
// Naming follows sherpa-onnx C API convention (PascalCase) for consistency.
//
// Safety contract (applies to EVERY function generated by sherpa_fn! below —
// documented here once instead of per-generated-fn; missing_safety_doc is
// suppressed inside the macro for the same reason): each pointer argument must
// be a valid, live sherpa-onnx object / NUL-terminated C string / sample
// buffer of the shape the corresponding sherpa-onnx C API expects, and must
// outlive the call. Returned pointers are owned by sherpa-onnx and must be
// released through the matching Destroy*/Free* wrapper.
// =============================================================================

macro_rules! sherpa_fn {
    // Generates a wrapper function with the C API name (PascalCase)
    // $(,)? 容忍 rustfmt 多行重排后的尾逗号（2026-12-17 实录：fmt 重排加尾逗号
    // 撞单行匹配器 = 38 处 no rules expected `)` 全仓编译炸）
    ($(#[$meta:meta])* $name:ident($($arg:ident : $arg_ty:ty),* $(,)?) -> $ret:ty) => {
        #[allow(non_snake_case)]
        #[allow(clippy::missing_safety_doc)] // Safety 契约统一见上方宏注释
        $(#[$meta])*
        pub unsafe fn $name($($arg : $arg_ty),*) -> $ret {
            let f = unsafe { get_fn::<unsafe fn($($arg_ty),*) -> $ret>(
                concat!(stringify!($name), "\0").as_bytes(),
            ) };
            unsafe { f($($arg),*) }
        }
    };
    // void return
    ($(#[$meta:meta])* $name:ident($($arg:ident : $arg_ty:ty),* $(,)?)) => {
        #[allow(non_snake_case)]
        #[allow(clippy::missing_safety_doc)] // Safety 契约统一见上方宏注释
        $(#[$meta])*
        pub unsafe fn $name($($arg : $arg_ty),*) {
            let f = unsafe { get_fn::<unsafe fn($($arg_ty),*)>(
                concat!(stringify!($name), "\0").as_bytes(),
            ) };
            unsafe { f($($arg),*) }
        }
    };
}

// ---- Offline Recognizer (STT) ----

sherpa_fn!(
    SherpaOnnxCreateOfflineRecognizer(
        config: *const SherpaOnnxOfflineRecognizerConfig,
    ) -> *const SherpaOnnxOfflineRecognizer
);
sherpa_fn!(SherpaOnnxDestroyOfflineRecognizer(recognizer: *const SherpaOnnxOfflineRecognizer));
sherpa_fn!(
    SherpaOnnxCreateOfflineStream(
        recognizer: *const SherpaOnnxOfflineRecognizer,
    ) -> *const SherpaOnnxOfflineStream
);
sherpa_fn!(SherpaOnnxDestroyOfflineStream(stream: *const SherpaOnnxOfflineStream));
sherpa_fn!(
    SherpaOnnxAcceptWaveformOffline(
        stream: *const SherpaOnnxOfflineStream,
        sample_rate: libc::c_int,
        samples: *const f32,
        n: libc::c_int,
    )
);
sherpa_fn!(
    SherpaOnnxDecodeOfflineStream(
        recognizer: *const SherpaOnnxOfflineRecognizer,
        stream: *const SherpaOnnxOfflineStream,
    )
);
sherpa_fn!(
    SherpaOnnxGetOfflineStreamResult(
        stream: *const SherpaOnnxOfflineStream,
    ) -> *const SherpaOnnxOfflineRecognizerResult
);
sherpa_fn!(
    SherpaOnnxDestroyOfflineRecognizerResult(result: *const SherpaOnnxOfflineRecognizerResult)
);

// ---- Online (streaming) Recognizer (STT) ----
// AcceptWaveform / DestroyOnlineStream / InputFinished 与声纹段共用同名 C 符号
// （同签名，已在下方 Speaker Embedding 段绑定），此处不重复绑定。

sherpa_fn!(
    SherpaOnnxCreateOnlineRecognizer(
        config: *const SherpaOnnxOnlineRecognizerConfig,
    ) -> *const SherpaOnnxOnlineRecognizer
);
sherpa_fn!(SherpaOnnxDestroyOnlineRecognizer(recognizer: *const SherpaOnnxOnlineRecognizer));
sherpa_fn!(
    SherpaOnnxCreateOnlineStream(
        recognizer: *const SherpaOnnxOnlineRecognizer,
    ) -> *const SherpaOnnxOnlineStream
);
sherpa_fn!(
    SherpaOnnxIsOnlineStreamReady(
        recognizer: *const SherpaOnnxOnlineRecognizer,
        stream: *const SherpaOnnxOnlineStream,
    ) -> libc::c_int
);
sherpa_fn!(
    SherpaOnnxDecodeOnlineStream(
        recognizer: *const SherpaOnnxOnlineRecognizer,
        stream: *const SherpaOnnxOnlineStream,
    )
);
sherpa_fn!(
    SherpaOnnxGetOnlineStreamResult(
        recognizer: *const SherpaOnnxOnlineRecognizer,
        stream: *const SherpaOnnxOnlineStream,
    ) -> *const SherpaOnnxOnlineRecognizerResult
);
sherpa_fn!(
    SherpaOnnxDestroyOnlineRecognizerResult(result: *const SherpaOnnxOnlineRecognizerResult)
);
sherpa_fn!(
    SherpaOnnxOnlineStreamIsEndpoint(
        recognizer: *const SherpaOnnxOnlineRecognizer,
        stream: *const SherpaOnnxOnlineStream,
    ) -> libc::c_int
);
sherpa_fn!(
    SherpaOnnxOnlineStreamReset(
        recognizer: *const SherpaOnnxOnlineRecognizer,
        stream: *const SherpaOnnxOnlineStream,
    )
);

// ---- VAD ----

sherpa_fn!(
    SherpaOnnxCreateVoiceActivityDetector(
        config: *const SherpaOnnxVadModelConfig,
        buffer_size_in_seconds: f32,
    ) -> *const SherpaOnnxVoiceActivityDetector
);
sherpa_fn!(SherpaOnnxDestroyVoiceActivityDetector(vad: *const SherpaOnnxVoiceActivityDetector));
sherpa_fn!(
    SherpaOnnxVoiceActivityDetectorAcceptWaveform(
        vad: *const SherpaOnnxVoiceActivityDetector,
        samples: *const f32,
        n: libc::c_int,
    )
);
sherpa_fn!(
    SherpaOnnxVoiceActivityDetectorEmpty(
        vad: *const SherpaOnnxVoiceActivityDetector,
    ) -> libc::c_int
);
sherpa_fn!(
    SherpaOnnxVoiceActivityDetectorDetected(
        vad: *const SherpaOnnxVoiceActivityDetector,
    ) -> libc::c_int
);
sherpa_fn!(
    SherpaOnnxVoiceActivityDetectorFront(
        vad: *const SherpaOnnxVoiceActivityDetector,
    ) -> *const SherpaOnnxSpeechSegment
);
sherpa_fn!(SherpaOnnxDestroySpeechSegment(segment: *const SherpaOnnxSpeechSegment));
sherpa_fn!(SherpaOnnxVoiceActivityDetectorPop(vad: *const SherpaOnnxVoiceActivityDetector));
sherpa_fn!(SherpaOnnxVoiceActivityDetectorFlush(vad: *const SherpaOnnxVoiceActivityDetector));
sherpa_fn!(SherpaOnnxVoiceActivityDetectorReset(vad: *const SherpaOnnxVoiceActivityDetector));

// ---- TTS ----
// Create and Generate are wrapped by C++ try/catch (cpp/safe_ffi.cpp)
// to prevent C++ exceptions from crossing the FFI boundary and aborting.

sherpa_fn!(SherpaOnnxDestroyOfflineTts(tts: *const SherpaOnnxOfflineTts));
sherpa_fn!(SherpaOnnxDestroyOfflineTtsGeneratedAudio(audio: *const SherpaOnnxGeneratedAudio));

#[cfg(target_os = "windows")]
unsafe extern "C" {
    fn safe_tts_create(
        create_fn: unsafe extern "C" fn(
            *const SherpaOnnxOfflineTtsConfig,
        ) -> *const SherpaOnnxOfflineTts,
        config: *const SherpaOnnxOfflineTtsConfig,
        out: *mut *const SherpaOnnxOfflineTts,
    ) -> libc::c_int;

    fn safe_tts_generate(
        generate_fn: unsafe extern "C" fn(
            *const SherpaOnnxOfflineTts,
            *const libc::c_char,
            libc::c_int,
            f32,
        ) -> *const SherpaOnnxGeneratedAudio,
        tts: *const SherpaOnnxOfflineTts,
        text: *const libc::c_char,
        sid: libc::c_int,
        speed: f32,
        out: *mut *const SherpaOnnxGeneratedAudio,
    ) -> libc::c_int;
}

/// Safe TTS create — catches C++ exceptions on Windows.
///
/// # Safety
///
/// `config` must be a valid, fully initialized `SherpaOnnxOfflineTtsConfig`
/// (built by this module from owned `CString` fields) and must outlive the
/// call; the FFI target reads through it. The returned pointer is owned by
/// sherpa-onnx and must be freed with `SherpaOnnxDestroyOfflineTts`.
pub unsafe fn safe_create_offline_tts(
    config: *const SherpaOnnxOfflineTtsConfig,
) -> Result<*const SherpaOnnxOfflineTts, String> {
    #[cfg(target_os = "windows")]
    {
        let create_fn: unsafe extern "C" fn(
            *const SherpaOnnxOfflineTtsConfig,
        ) -> *const SherpaOnnxOfflineTts = unsafe { *get_raw_fn(b"SherpaOnnxCreateOfflineTts\0") };
        let mut out: *const SherpaOnnxOfflineTts = std::ptr::null();
        let rc = unsafe { safe_tts_create(create_fn, config, &mut out) };
        if rc != 0 {
            Err("sherpa-onnx TTS create threw C++ exception".into())
        } else if out.is_null() {
            Err("sherpa-onnx TTS create returned null".into())
        } else {
            Ok(out)
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let create_fn: unsafe extern "C" fn(
            *const SherpaOnnxOfflineTtsConfig,
        ) -> *const SherpaOnnxOfflineTts = unsafe { *get_raw_fn(b"SherpaOnnxCreateOfflineTts\0") };
        let out = unsafe { create_fn(config) };
        if out.is_null() {
            Err("sherpa-onnx TTS create returned null".into())
        } else {
            Ok(out)
        }
    }
}

/// Safe TTS generate — catches C++ exceptions on Windows.
///
/// # Safety
///
/// `tts` must be a live engine pointer returned by [`safe_create_offline_tts`]
/// and `text` a valid NUL-terminated C string; both are read by the FFI
/// target and must outlive the call. The returned pointer is owned by
/// sherpa-onnx and must be freed with
/// `SherpaOnnxDestroyOfflineTtsGeneratedAudio`.
pub unsafe fn safe_tts_generate_audio(
    tts: *const SherpaOnnxOfflineTts,
    text: *const libc::c_char,
    sid: libc::c_int,
    speed: f32,
) -> Result<*const SherpaOnnxGeneratedAudio, String> {
    #[cfg(target_os = "windows")]
    {
        let generate_fn: unsafe extern "C" fn(
            *const SherpaOnnxOfflineTts,
            *const libc::c_char,
            libc::c_int,
            f32,
        ) -> *const SherpaOnnxGeneratedAudio =
            unsafe { *get_raw_fn(b"SherpaOnnxOfflineTtsGenerate\0") };
        let mut out: *const SherpaOnnxGeneratedAudio = std::ptr::null();
        let rc = unsafe { safe_tts_generate(generate_fn, tts, text, sid, speed, &mut out) };
        if rc != 0 {
            Err("sherpa-onnx TTS generate threw C++ exception".into())
        } else if out.is_null() {
            Err("sherpa-onnx TTS generate returned null".into())
        } else {
            Ok(out)
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let generate_fn: unsafe extern "C" fn(
            *const SherpaOnnxOfflineTts,
            *const libc::c_char,
            libc::c_int,
            f32,
        ) -> *const SherpaOnnxGeneratedAudio =
            unsafe { *get_raw_fn(b"SherpaOnnxOfflineTtsGenerate\0") };
        let out = unsafe { generate_fn(tts, text, sid, speed) };
        if out.is_null() {
            Err("sherpa-onnx TTS generate returned null".into())
        } else {
            Ok(out)
        }
    }
}

// ---- Linear Resampler ----

sherpa_fn!(
    SherpaOnnxCreateLinearResampler(
        samp_rate_in: f32,
        samp_rate_out: f32,
        filter_cutoff_freq: f32,
        num_zeros: libc::c_int,
    ) -> *const SherpaOnnxLinearResampler
);
sherpa_fn!(SherpaOnnxDestroyLinearResampler(resampler: *const SherpaOnnxLinearResampler));
sherpa_fn!(
    SherpaOnnxLinearResamplerResample(
        resampler: *const SherpaOnnxLinearResampler,
        input: *const f32,
        input_dim: libc::c_int,
        n: libc::c_int,
        flush: libc::c_int,
        output: *mut *mut f32,
        output_dim: *mut libc::c_int,
        output_n: *mut libc::c_int,
    ) -> libc::c_int
);
sherpa_fn!(SherpaOnnxLinearResamplerReset(resampler: *const SherpaOnnxLinearResampler));

// ---- Wave I/O ----

sherpa_fn!(SherpaOnnxReadWave(filename: *const libc::c_char) -> *const SherpaOnnxWave);
sherpa_fn!(SherpaOnnxFreeWave(wave: *const SherpaOnnxWave));
sherpa_fn!(
    SherpaOnnxWriteWave(
        samples: *const f32,
        n: libc::c_int,
        sample_rate: libc::c_int,
        filename: *const libc::c_char,
    ) -> libc::c_int
);

// ---- Offline Punctuation ----

sherpa_fn!(
    SherpaOnnxCreateOfflinePunctuation(
        config: *const SherpaOnnxOfflinePunctuationConfig,
    ) -> *const SherpaOnnxOfflinePunctuation
);
sherpa_fn!(SherpaOnnxDestroyOfflinePunctuation(punct: *const SherpaOnnxOfflinePunctuation));
sherpa_fn!(
    SherpaOfflinePunctuationAddPunct(
        punct: *const SherpaOnnxOfflinePunctuation,
        text: *const libc::c_char,
    ) -> *const libc::c_char
);
sherpa_fn!(SherpaOfflinePunctuationFreeText(text: *const libc::c_char));

// ---- Speaker Embedding Extractor ----

sherpa_fn!(
    SherpaOnnxCreateSpeakerEmbeddingExtractor(
        config: *const SherpaOnnxSpeakerEmbeddingExtractorConfig,
    ) -> *const SherpaOnnxSpeakerEmbeddingExtractor
);
sherpa_fn!(
    SherpaOnnxDestroySpeakerEmbeddingExtractor(
        extractor: *const SherpaOnnxSpeakerEmbeddingExtractor,
    )
);
sherpa_fn!(
    SherpaOnnxSpeakerEmbeddingExtractorDim(
        extractor: *const SherpaOnnxSpeakerEmbeddingExtractor,
    ) -> libc::c_int
);
sherpa_fn!(
    SherpaOnnxSpeakerEmbeddingExtractorCreateStream(
        extractor: *const SherpaOnnxSpeakerEmbeddingExtractor,
    ) -> *const SherpaOnnxOnlineStream
);
sherpa_fn!(
    SherpaOnnxSpeakerEmbeddingExtractorIsReady(
        extractor: *const SherpaOnnxSpeakerEmbeddingExtractor,
        stream: *const SherpaOnnxOnlineStream,
    ) -> libc::c_int
);
sherpa_fn!(
    SherpaOnnxSpeakerEmbeddingExtractorComputeEmbedding(
        extractor: *const SherpaOnnxSpeakerEmbeddingExtractor,
        stream: *const SherpaOnnxOnlineStream,
    ) -> *const libc::c_float
);
sherpa_fn!(SherpaOnnxSpeakerEmbeddingExtractorDestroyEmbedding(v: *const libc::c_float));

// ---- Speaker Embedding OnlineStream ----

sherpa_fn!(
    SherpaOnnxOnlineStreamAcceptWaveform(
        stream: *const SherpaOnnxOnlineStream,
        sample_rate: libc::c_int,
        samples: *const libc::c_float,
        n: libc::c_int,
    )
);
sherpa_fn!(SherpaOnnxDestroyOnlineStream(stream: *const SherpaOnnxOnlineStream));
sherpa_fn!(SherpaOnnxOnlineStreamInputFinished(stream: *const SherpaOnnxOnlineStream));

// ---- Speaker Embedding Manager ----

sherpa_fn!(
    SherpaOnnxCreateSpeakerEmbeddingManager(
        dim: libc::c_int,
    ) -> *const SherpaOnnxSpeakerEmbeddingManager
);
sherpa_fn!(
    SherpaOnnxDestroySpeakerEmbeddingManager(manager: *const SherpaOnnxSpeakerEmbeddingManager)
);
sherpa_fn!(
    SherpaOnnxSpeakerEmbeddingManagerAdd(
        manager: *const SherpaOnnxSpeakerEmbeddingManager,
        name: *const libc::c_char,
        v: *const libc::c_float,
    ) -> libc::c_int
);
sherpa_fn!(
    SherpaOnnxSpeakerEmbeddingManagerAddListFlattened(
        manager: *const SherpaOnnxSpeakerEmbeddingManager,
        name: *const libc::c_char,
        v: *const libc::c_float,
        n: libc::c_int,
    ) -> libc::c_int
);
sherpa_fn!(
    SherpaOnnxSpeakerEmbeddingManagerRemove(
        manager: *const SherpaOnnxSpeakerEmbeddingManager,
        name: *const libc::c_char,
    ) -> libc::c_int
);
sherpa_fn!(
    SherpaOnnxSpeakerEmbeddingManagerSearch(
        manager: *const SherpaOnnxSpeakerEmbeddingManager,
        v: *const libc::c_float,
        threshold: libc::c_float,
    ) -> *const libc::c_char
);
sherpa_fn!(SherpaOnnxSpeakerEmbeddingManagerFreeSearch(name: *const libc::c_char));
sherpa_fn!(
    SherpaOnnxSpeakerEmbeddingManagerVerify(
        manager: *const SherpaOnnxSpeakerEmbeddingManager,
        name: *const libc::c_char,
        v: *const libc::c_float,
        threshold: libc::c_float,
    ) -> libc::c_int
);
sherpa_fn!(
    SherpaOnnxSpeakerEmbeddingManagerGetAllSpeakers(
        manager: *const SherpaOnnxSpeakerEmbeddingManager,
    ) -> *const *const libc::c_char
);
sherpa_fn!(SherpaOnnxSpeakerEmbeddingManagerFreeAllSpeakers(names: *const *const libc::c_char));
sherpa_fn!(
    SherpaOnnxSpeakerEmbeddingManagerContains(
        manager: *const SherpaOnnxSpeakerEmbeddingManager,
        name: *const libc::c_char,
    ) -> libc::c_int
);
sherpa_fn!(
    SherpaOnnxSpeakerEmbeddingManagerNumSpeakers(
        manager: *const SherpaOnnxSpeakerEmbeddingManager,
    ) -> libc::c_int
);

// =============================================================================
// Helper
// =============================================================================

pub fn null_cstr() -> *const libc::c_char {
    static EMPTY: &[u8; 1] = b"\0";
    EMPTY.as_ptr() as *const libc::c_char
}

pub fn to_cstr(s: &str) -> CString {
    CString::new(s).unwrap_or_else(|_| CString::new("").unwrap())
}

// =============================================================================
// Tests (覆盖率，) — 纯 helper + 未初始化状态判定
// =============================================================================

#[cfg(test)]
mod sherpa_tests;
