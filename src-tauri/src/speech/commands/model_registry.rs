/// Model file descriptor — a single file that belongs to a model.
pub struct ModelFile {
    pub filename: &'static str,    // Local filename (e.g. "ggml-tiny.bin")
    pub remote_path: &'static str, // Remote path relative to repo root
    /// SHA-256 of the raw file bytes (matches HuggingFace LFS `lfs.oid`).
    /// Leave empty ("") to skip verification for this file.
    pub sha1: &'static str,
}

/// Full configuration for a downloadable model.
pub struct ModelConfig {
    pub repo: &'static str,
    pub branch: &'static str,
    pub files: Vec<ModelFile>,
    pub subdirectory: Option<&'static str>, // Local subdirectory to store files in
}

// Hugging Face defaults
const DEFAULT_HF_REPO: &str = "ggerganov/whisper.cpp";
// Commits, never "main": a file its owner replaces no longer matches the
// checksum here, and every new download fails (the speaker model, Nov 2026).
const DEFAULT_HF_BRANCH: &str = "5359861c739e955e79d9a303bcbc70fb988958b1";

/// Build a single-file Whisper model config using the default HF repo.
fn single_file_whisper(filename: &'static str, sha256: &'static str) -> ModelConfig {
    ModelConfig {
        repo: DEFAULT_HF_REPO,
        branch: DEFAULT_HF_BRANCH,
        files: vec![ModelFile {
            filename,
            remote_path: filename,
            sha1: sha256, // field kept as sha1 for structural compat; now holds SHA-256
        }],
        subdirectory: None,
    }
}

/// Build a Whisper model config that bundles the weight binary with its
/// companion CoreML encoder archive (`ggml-{stem}-encoder.mlmodelc.zip`).
///
/// On Apple Silicon the downloader fetches + extracts both files so
/// `whisper.rs` finds the `ggml-{stem}-encoder.mlmodelc` directory next to
/// the `.bin` and activates the CoreML ANE backend automatically. On other
/// platforms the downloader skips the `.zip` entry (see `downloader.rs`).
fn whisper_with_coreml(
    bin_filename: &'static str,
    bin_sha256: &'static str,
    encoder_dirname: &'static str,
    encoder_zip: &'static str,
    encoder_sha256: &'static str,
) -> ModelConfig {
    ModelConfig {
        repo: DEFAULT_HF_REPO,
        branch: DEFAULT_HF_BRANCH,
        files: vec![
            ModelFile {
                filename: bin_filename,
                remote_path: bin_filename,
                sha1: bin_sha256,
            },
            ModelFile {
                filename: encoder_dirname,
                remote_path: encoder_zip,
                sha1: encoder_sha256,
            },
        ],
        subdirectory: None,
    }
}

/// Returns true when a registry file entry is a CoreML encoder bundle
/// (a `.mlmodelc` directory delivered as a `.zip` archive).
pub fn is_coreml_bundle_file(filename: &str, remote_path: &str) -> bool {
    filename.ends_with(".mlmodelc") || remote_path.ends_with(".mlmodelc.zip")
}

/// True only on macOS Apple Silicon builds, where the ANE can execute the
/// CoreML encoder graph. Everywhere else the companion bundle is skipped.
pub fn coreml_companion_supported() -> bool {
    cfg!(all(target_os = "macos", target_arch = "aarch64"))
}

/// Look up the download configuration for a model by its ID.
/// Returns `None` if the model ID is not recognised.
/// Speaker recognition (voiceprints): CAM++ trained on VoxCeleb, from 3D-Speaker,
/// as published by the sherpa-onnx project. Input: 80-band fbank; output: 192-d.
pub const SPEAKER_MODEL_ID: &str = "speaker-campplus-en";
pub const SPEAKER_MODEL_DIR: &str = "speaker";
pub const SPEAKER_MODEL_FILE: &str = "3dspeaker_speech_campplus_sv_en_voxceleb_16k.onnx";

/// Speaker diarization ("who spoke when") for the call channel: NVIDIA
/// Nemotron-3 Diarization. One model choice everywhere; the download is the
/// MLX BF16 conversion on Apple Silicon and transcribe.cpp's own BF16 GGUF
/// elsewhere. Neither is quantized.
pub const DIARIZATION_MODEL_ID: &str = "diarization-nemotron3";
pub const DIARIZATION_MODEL_DIR: &str = "diarization-nemotron3";
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub const DIARIZATION_MODEL_FILE: &str = "model.safetensors";
#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
pub const DIARIZATION_MODEL_FILE: &str = "Nemotron-3-Diarization-BF16.gguf";

/// The meeting speaker models that are not installed, by the name Settings
/// shows. Meetings need both: separation tells the people apart, recognition
/// names them across meetings. Without them a call is "You" and "Remote
/// Participant", and an in-person meeting one speaker.
pub fn missing_meeting_speaker_models() -> Vec<&'static str> {
    let mut missing = Vec::new();
    if crate::meetings::neural_diarizer::model_path().is_none() {
        missing.push("speaker separation");
    }
    if !crate::meetings::speaker_embedding::SpeakerEmbeddingEngine::default_model_path().is_some_and(|p| p.exists()) {
        missing.push("speaker recognition");
    }
    missing
}

/// The message for a meeting that cannot start because `missing` models are
/// not installed.
pub fn meeting_models_missing_message(missing: &[&str]) -> String {
    format!(
        "Meetings need the Meeting speakers download (the {} model {} missing). Install it in Settings → Models, then try again.",
        missing.join(" and "),
        if missing.len() == 1 { "is" } else { "are" },
    )
}

fn diarization_model_config() -> ModelConfig {
    // Pinned commits: both conversions are new and may be re-exported.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    let (repo, commit, sha) = (
        "mlx-community/Nemotron-3-Diarization",
        "59ed2dbfc1346dcea9d423c71306a3a2499c568f",
        "21e8427d1795c9c46c5800f56b16061734ffd0dcadd71d9bcf0b4d6ef7261da5",
    );
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    let (repo, commit, sha) = (
        // From the engine's own project: other conversions miss fields it reads.
        "handy-computer/Nemotron-3-Diarization-gguf",
        "dfb4385f5adcd8a108821404b787dbf3835b4590",
        "652f1355abeaca953a126f4241828f60ca45d07c6b4648228e571faffc358c6d",
    );
    ModelConfig {
        repo,
        branch: commit,
        files: vec![ModelFile {
            filename: DIARIZATION_MODEL_FILE,
            remote_path: DIARIZATION_MODEL_FILE,
            sha1: sha,
        }],
        subdirectory: Some(DIARIZATION_MODEL_DIR),
    }
}

/// Public page for a model's source repository, for the "Hugging Face" link in
/// Settings. GitHub release assets link to the project's releases instead.
pub fn model_page_url(model_id: &str) -> Option<String> {
    let repo = get_model_config(model_id)?.repo;
    match repo.strip_prefix("github-release:") {
        Some(github) => Some(format!("https://github.com/{github}/releases")),
        None if repo.contains('/') && !repo.contains(':') => Some(format!("https://huggingface.co/{repo}")),
        None => None,
    }
}

/// Page links for the given model ids; ids without a known source are left out.
#[tauri::command]
pub fn get_model_page_urls(ids: Vec<String>) -> std::collections::HashMap<String, String> {
    ids.into_iter()
        .filter_map(|id| model_page_url(&id).map(|url| (id, url)))
        .collect()
}

/// The id the Whisper loader and `list_models` use ("tiny.en") for a Settings
/// catalog id ("whisper-tiny-en"): the weights file name without `ggml-` and
/// `.bin`. None for ids that are not Whisper weights (other engines, CoreML
/// encoders, ids that are already list ids).
pub fn whisper_list_id(catalog_id: &str) -> Option<String> {
    if !catalog_id.starts_with("whisper-") {
        return None;
    }
    let config = get_model_config(catalog_id)?;
    let weights = config.files.iter().find(|f| f.filename.ends_with(".bin"))?;
    Some(
        weights
            .filename
            .trim_start_matches("ggml-")
            .trim_end_matches(".bin")
            .to_string(),
    )
}

pub fn get_model_config(model_id: &str) -> Option<ModelConfig> {
    match model_id {
        DIARIZATION_MODEL_ID => Some(diarization_model_config()),
        SPEAKER_MODEL_ID => Some(ModelConfig {
            repo: "csukuangfj/speaker-embedding-models",
            branch: "0743f301363dec56491a490f6d6cbc9d67f9a3bf",
            files: vec![ModelFile {
                filename: SPEAKER_MODEL_FILE,
                remote_path: SPEAKER_MODEL_FILE,
                sha1: "357a834f702b80161e5b981182c038e18553c1f2ca752ed6cec2052365d4129b",
            }],
            subdirectory: Some(SPEAKER_MODEL_DIR),
        }),
        // ── Whisper Tiny ──────────────────────────────────────────────────────
        // Full-precision variants bundle the CoreML ANE encoder so a single
        // "Download Model" click pulls both files on Apple Silicon.
        "whisper-tiny" => Some(whisper_with_coreml(
            "ggml-tiny.bin",
            "be07e048e1e599ad46341c8d2a135645097a538221678b7acdd1b1919c6e1b21",
            "ggml-tiny-encoder.mlmodelc",
            "ggml-tiny-encoder.mlmodelc.zip",
            "c88cbd2648e1f5415092bcf5256add463a0f19943e6938f46e8d4ffdebd47739",
        )),
        "whisper-tiny-q5_1" => Some(single_file_whisper(
            "ggml-tiny-q5_1.bin",
            "818710568da3ca15689e31a743197b520007872ff9576237bda97bd1b469c3d7",
        )),
        "whisper-tiny-q8_0" => Some(single_file_whisper(
            "ggml-tiny-q8_0.bin",
            "c2085835d3f50733e2ff6e4b41ae8a2b8d8110461e18821b09a15c40c42d1cca",
        )),
        "whisper-tiny-en" => Some(whisper_with_coreml(
            "ggml-tiny.en.bin",
            "921e4cf8686fdd993dcd081a5da5b6c365bfde1162e72b08d75ac75289920b1f",
            "ggml-tiny.en-encoder.mlmodelc",
            "ggml-tiny.en-encoder.mlmodelc.zip",
            "82b32eef73c94bb0c432a776a047b757d9525c26d84038a15d8798d7c8d1ee58",
        )),
        "whisper-tiny-en-q5_1" => Some(single_file_whisper(
            "ggml-tiny.en-q5_1.bin",
            "c77c5766f1cef09b6b7d47f21b546cbddd4157886b3b5d6d4f709e91e66c7c2b",
        )),
        "whisper-tiny-en-q8_0" => Some(single_file_whisper(
            "ggml-tiny.en-q8_0.bin",
            "5bc2b3860aa151a4c6e7bb095e1fcce7cf12c7b020ca08dcec0c6d018bb7dd94",
        )),

        // ── Whisper Base ──────────────────────────────────────────────────────
        "whisper-base" => Some(whisper_with_coreml(
            "ggml-base.bin",
            "60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe",
            "ggml-base-encoder.mlmodelc",
            "ggml-base-encoder.mlmodelc.zip",
            "7e6ab77041942572f239b5b602f8aaa1c3ed29d73e3d8f20abea03a773541089",
        )),
        "whisper-base-q5_1" => Some(single_file_whisper(
            "ggml-base-q5_1.bin",
            "422f1ae452ade6f30a004d7e5c6a43195e4433bc370bf23fac9cc591f01a8898",
        )),
        "whisper-base-q8_0" => Some(single_file_whisper(
            "ggml-base-q8_0.bin",
            "c577b9a86e7e048a0b7eada054f4dd79a56bbfa911fbdacf900ac5b567cbb7d9",
        )),
        "whisper-base-en" => Some(whisper_with_coreml(
            "ggml-base.en.bin",
            "a03779c86df3323075f5e796cb2ce5029f00ec8869eee3fdfb897afe36c6d002",
            "ggml-base.en-encoder.mlmodelc",
            "ggml-base.en-encoder.mlmodelc.zip",
            "8cf860309e2449e2bdc8be834cf838ab2565747ecc8c0ef914ef5975115e192b",
        )),
        "whisper-base-en-q5_1" => Some(single_file_whisper(
            "ggml-base.en-q5_1.bin",
            "4baf70dd0d7c4247ba2b81fafd9c01005ac77c2f9ef064e00dcf195d0e2fdd2f",
        )),
        "whisper-base-en-q8_0" => Some(single_file_whisper(
            "ggml-base.en-q8_0.bin",
            "a4d4a0768075e13cfd7e19df3ae2dbc4a68d37d36a7dad45e8410c9a34f8c87e",
        )),

        // ── Whisper Small ─────────────────────────────────────────────────────
        "whisper-small" => Some(whisper_with_coreml(
            "ggml-small.bin",
            "1be3a9b2063867b937e64e2ec7483364a79917e157fa98c5d94b5c1fffea987b",
            "ggml-small-encoder.mlmodelc",
            "ggml-small-encoder.mlmodelc.zip",
            "de43fb9fed471e95c19e60ae67575c2bf09e8fb607016da171b06ddad313988b",
        )),
        "whisper-small-q5_1" => Some(single_file_whisper(
            "ggml-small-q5_1.bin",
            "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb",
        )),
        "whisper-small-q8_0" => Some(single_file_whisper(
            "ggml-small-q8_0.bin",
            "49c8fb02b65e6049d5fa6c04f81f53b867b5ec9540406812c643f177317f779f",
        )),
        "whisper-small-en" => Some(whisper_with_coreml(
            "ggml-small.en.bin",
            "c6138d6d58ecc8322097e0f987c32f1be8bb0a18532a3f88f734d1bbf9c41e5d",
            "ggml-small.en-encoder.mlmodelc",
            "ggml-small.en-encoder.mlmodelc.zip",
            "b2ef1c506378b825b4b4341979a93e1656b5d6c129f17114cfb8fb78aabc2f89",
        )),
        "whisper-small-en-q5_1" => Some(single_file_whisper(
            "ggml-small.en-q5_1.bin",
            "bfdff4894dcb76bbf647d56263ea2a96645423f1669176f4844a1bf8e478ad30",
        )),
        "whisper-small-en-q8_0" => Some(single_file_whisper(
            "ggml-small.en-q8_0.bin",
            "67a179f608ea6114bd3fdb9060e762b588a3fb3bd00c4387971be4d177958067",
        )),

        // ── Whisper Medium ────────────────────────────────────────────────────
        "whisper-medium" => Some(whisper_with_coreml(
            "ggml-medium.bin",
            "6c14d5adee5f86394037b4e4e8b59f1673b6cee10e3cf0b11bbdbee79c156208",
            "ggml-medium-encoder.mlmodelc",
            "ggml-medium-encoder.mlmodelc.zip",
            "79b0b8d436d47d3f24dd3afc91f19447dd686a4f37521b2f6d9c30a642133fbd",
        )),
        "whisper-medium-q5_0" => Some(single_file_whisper(
            "ggml-medium-q5_0.bin",
            "19fea4b380c3a618ec4723c3eef2eb785ffba0d0538cf43f8f235e7b3b34220f",
        )),
        "whisper-medium-q8_0" => Some(single_file_whisper(
            "ggml-medium-q8_0.bin",
            "42a1ffcbe4167d224232443396968db4d02d4e8e87e213d3ee2e03095dea6502",
        )),
        "whisper-medium-en" => Some(whisper_with_coreml(
            "ggml-medium.en.bin",
            "cc37e93478338ec7700281a7ac30a10128929eb8f427dda2e865faa8f6da4356",
            "ggml-medium.en-encoder.mlmodelc",
            "ggml-medium.en-encoder.mlmodelc.zip",
            "cdc44fee3c62b5743913e3147ed75f4e8ecfb52dd7a0f0f7387094b406ff0ee6",
        )),
        "whisper-medium-en-q5_0" => Some(single_file_whisper(
            "ggml-medium.en-q5_0.bin",
            "76733e26ad8fe1c7a5bf7531a9d41917b2adc0f20f2e4f5531688a8c6cd88eb0",
        )),
        "whisper-medium-en-q8_0" => Some(single_file_whisper(
            "ggml-medium.en-q8_0.bin",
            "43fa2cd084de5a04399a896a9a7a786064e221365c01700cea4666005218f11c",
        )),

        // ── Whisper Large ─────────────────────────────────────────────────────
        "whisper-large-v1" => Some(single_file_whisper(
            "ggml-large-v1.bin",
            "7d99f41a10525d0206bddadd86760181fa920438b6b33237e3118ff6c83bb53d",
        )),
        "whisper-large-v2" => Some(single_file_whisper(
            "ggml-large-v2.bin",
            "9a423fe4d40c82774b6af34115b8b935f34152246eb19e80e376071d3f999487",
        )),
        "whisper-large-v2-q5_0" => Some(single_file_whisper(
            "ggml-large-v2-q5_0.bin",
            "3a214837221e4530dbc1fe8d734f302af393eb30bd0ed046042ebf4baf70f6f2",
        )),
        "whisper-large-v2-q8_0" => Some(single_file_whisper(
            "ggml-large-v2-q8_0.bin",
            "fef54e6d898246a65c8285bfa83bd1807e27fadf54d5d4e81754c47634737e8c",
        )),
        "whisper-large-v3" => Some(whisper_with_coreml(
            "ggml-large-v3.bin",
            "64d182b440b98d5203c4f9bd541544d84c605196c4f7b845dfa11fb23594d1e2",
            "ggml-large-v3-encoder.mlmodelc",
            "ggml-large-v3-encoder.mlmodelc.zip",
            "47837be7594a29429ec08620043390c4d6d467f8bd362df09e9390ace76a55a4",
        )),
        "whisper-large-v3-q5_0" => Some(single_file_whisper(
            "ggml-large-v3-q5_0.bin",
            "d75795ecff3f83b5faa89d1900604ad8c780abd5739fae406de19f23ecd98ad1",
        )),
        "whisper-large-v3-turbo" => Some(whisper_with_coreml(
            "ggml-large-v3-turbo.bin",
            "1fc70f774d38eb169993ac391eea357ef47c88757ef72ee5943879b7e8e2bc69",
            "ggml-large-v3-turbo-encoder.mlmodelc",
            "ggml-large-v3-turbo-encoder.mlmodelc.zip",
            "84bedfe895bd7b5de6e8e89a0803dfc5addf8c0c5bc4c937451716bf7cf7988a",
        )),
        "whisper-large-v3-turbo-q5_0" => Some(single_file_whisper(
            "ggml-large-v3-turbo-q5_0.bin",
            "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2",
        )),
        "whisper-large-v3-turbo-q8_0" => Some(single_file_whisper(
            "ggml-large-v3-turbo-q8_0.bin",
            "317eb69c11673c9de1e1f0d459b253999804ec71ac4c23c17ecf5fbe24e259a1",
        )),

        // ── Whisper CoreML Encoders (macOS Apple Silicon) ─────────────────────
        // SHA-256 sourced from HuggingFace LFS metadata (lfs.oid).
        // whisper.cpp automatically uses CoreML when the .mlmodelc directory is present.
        "whisper-tiny-coreml" => Some(ModelConfig {
            repo: DEFAULT_HF_REPO,
            branch: DEFAULT_HF_BRANCH,
            files: vec![ModelFile {
                filename: "ggml-tiny-encoder.mlmodelc",
                remote_path: "ggml-tiny-encoder.mlmodelc.zip",
                sha1: "c88cbd2648e1f5415092bcf5256add463a0f19943e6938f46e8d4ffdebd47739",
            }],
            subdirectory: None,
        }),
        "whisper-tiny-en-coreml" => Some(ModelConfig {
            repo: DEFAULT_HF_REPO,
            branch: DEFAULT_HF_BRANCH,
            files: vec![ModelFile {
                filename: "ggml-tiny.en-encoder.mlmodelc",
                remote_path: "ggml-tiny.en-encoder.mlmodelc.zip",
                sha1: "82b32eef73c94bb0c432a776a047b757d9525c26d84038a15d8798d7c8d1ee58",
            }],
            subdirectory: None,
        }),
        "whisper-base-coreml" => Some(ModelConfig {
            repo: DEFAULT_HF_REPO,
            branch: DEFAULT_HF_BRANCH,
            files: vec![ModelFile {
                filename: "ggml-base-encoder.mlmodelc",
                remote_path: "ggml-base-encoder.mlmodelc.zip",
                sha1: "7e6ab77041942572f239b5b602f8aaa1c3ed29d73e3d8f20abea03a773541089",
            }],
            subdirectory: None,
        }),
        "whisper-base-en-coreml" => Some(ModelConfig {
            repo: DEFAULT_HF_REPO,
            branch: DEFAULT_HF_BRANCH,
            files: vec![ModelFile {
                filename: "ggml-base.en-encoder.mlmodelc",
                remote_path: "ggml-base.en-encoder.mlmodelc.zip",
                sha1: "8cf860309e2449e2bdc8be834cf838ab2565747ecc8c0ef914ef5975115e192b",
            }],
            subdirectory: None,
        }),
        "whisper-small-coreml" => Some(ModelConfig {
            repo: DEFAULT_HF_REPO,
            branch: DEFAULT_HF_BRANCH,
            files: vec![ModelFile {
                filename: "ggml-small-encoder.mlmodelc",
                remote_path: "ggml-small-encoder.mlmodelc.zip",
                sha1: "de43fb9fed471e95c19e60ae67575c2bf09e8fb607016da171b06ddad313988b",
            }],
            subdirectory: None,
        }),
        "whisper-small-en-coreml" => Some(ModelConfig {
            repo: DEFAULT_HF_REPO,
            branch: DEFAULT_HF_BRANCH,
            files: vec![ModelFile {
                filename: "ggml-small.en-encoder.mlmodelc",
                remote_path: "ggml-small.en-encoder.mlmodelc.zip",
                sha1: "b2ef1c506378b825b4b4341979a93e1656b5d6c129f17114cfb8fb78aabc2f89",
            }],
            subdirectory: None,
        }),
        "whisper-medium-coreml" => Some(ModelConfig {
            repo: DEFAULT_HF_REPO,
            branch: DEFAULT_HF_BRANCH,
            files: vec![ModelFile {
                filename: "ggml-medium-encoder.mlmodelc",
                remote_path: "ggml-medium-encoder.mlmodelc.zip",
                sha1: "79b0b8d436d47d3f24dd3afc91f19447dd686a4f37521b2f6d9c30a642133fbd",
            }],
            subdirectory: None,
        }),
        "whisper-medium-en-coreml" => Some(ModelConfig {
            repo: DEFAULT_HF_REPO,
            branch: DEFAULT_HF_BRANCH,
            files: vec![ModelFile {
                filename: "ggml-medium.en-encoder.mlmodelc",
                remote_path: "ggml-medium.en-encoder.mlmodelc.zip",
                sha1: "cdc44fee3c62b5743913e3147ed75f4e8ecfb52dd7a0f0f7387094b406ff0ee6",
            }],
            subdirectory: None,
        }),
        "whisper-large-v3-coreml" => Some(ModelConfig {
            repo: DEFAULT_HF_REPO,
            branch: DEFAULT_HF_BRANCH,
            files: vec![ModelFile {
                filename: "ggml-large-v3-encoder.mlmodelc",
                remote_path: "ggml-large-v3-encoder.mlmodelc.zip",
                sha1: "47837be7594a29429ec08620043390c4d6d467f8bd362df09e9390ace76a55a4",
            }],
            subdirectory: None,
        }),
        "whisper-large-v3-turbo-coreml" => Some(ModelConfig {
            repo: DEFAULT_HF_REPO,
            branch: DEFAULT_HF_BRANCH,
            files: vec![ModelFile {
                filename: "ggml-large-v3-turbo-encoder.mlmodelc",
                remote_path: "ggml-large-v3-turbo-encoder.mlmodelc.zip",
                sha1: "84bedfe895bd7b5de6e8e89a0803dfc5addf8c0c5bc4c937451716bf7cf7988a",
            }],
            subdirectory: None,
        }),

        // SHA-256 from Hugging Face's LFS metadata (lfs.oid).
        "granite-speech-5" => Some(ModelConfig {
            repo: "handy-computer/granite-speech-5.0-470m-turboctc-gguf",
            branch: "0cf5be9f4bcd479989e6a24d142094d34d552daa",
            files: vec![ModelFile {
                filename: "granite-speech-5.0-470m-turboctc-F16.gguf",
                remote_path: "granite-speech-5.0-470m-turboctc-F16.gguf",
                sha1: "ce9fa4971549def08b6bcb78fd61f7dec326158d5a13576a1f995e0a04b732a7",
            }],
            subdirectory: Some("granite-speech-5"),
        }),
        "cohere-transcribe-2.0-nano" => Some(ModelConfig {
            repo: "handy-computer/cohere-transcribe-2.0-nano-gguf",
            branch: "e964315c3683c5c767418452ccce0819f455ac11",
            files: vec![ModelFile {
                filename: "cohere-transcribe-2.0-nano-Q8_0.gguf",
                remote_path: "cohere-transcribe-2.0-nano-Q8_0.gguf",
                sha1: "2afb16bce03e75f2c25aefc3dbc0eaba8734a98a6ddb3bba50147d6b6fcbcd89",
            }],
            subdirectory: Some("cohere-transcribe-2.0-nano"),
        }),
        "cohere-transcribe-2.0" => Some(ModelConfig {
            repo: "handy-computer/cohere-transcribe-2.0-gguf",
            branch: "c5ee570b152bafdede71a08da15a10526d889209",
            files: vec![ModelFile {
                filename: "cohere-transcribe-2.0-Q8_0.gguf",
                remote_path: "cohere-transcribe-2.0-Q8_0.gguf",
                sha1: "5541edf296d1c2eac72aa299d653ad750dc1161c8986e1a3df560c3f1507d9ca",
            }],
            subdirectory: Some("cohere-transcribe-2.0"),
        }),
        "granite-speech-5-nc" => Some(ModelConfig {
            repo: "handy-computer/granite-speech-5.0-470m-turboctc-nc-gguf",
            branch: "73e511af2e488994672379a3e5f9307b51d173c9",
            files: vec![ModelFile {
                filename: "granite-speech-5.0-470m-turboctc-nc-F16.gguf",
                remote_path: "granite-speech-5.0-470m-turboctc-nc-F16.gguf",
                sha1: "baceebaaf85210f50463dfec059eb46ae6dbea8ea9a090500fbdee4f92b0c302",
            }],
            subdirectory: Some("granite-speech-5-nc"),
        }),

        "taurscribe-actions-4b-q4" => Some(ModelConfig {
            repo: "Abdullahu5mani/Taurscribe-Actions-4B-GGUF",
            branch: "98b0d23ef2f7a11d522225a29c6ecb702afbf306",
            files: vec![ModelFile {
                filename: "taurscribe-actions-4b-Q4_0.gguf",
                remote_path: "taurscribe-actions-4b-Q4_0.gguf",
                sha1: "7672a699dc4bee0e82b62d14aac276ef13b96b9665fea998113c46e7d19cd796",
            }],
            subdirectory: Some("taurscribe_actions"),
        }),
        // Replaced by Taurscribe Actions; still used and deletable where installed.
        "nuextract3-4b-q4" => Some(ModelConfig {
            repo: "numind/NuExtract3-GGUF",
            branch: "28a1aae6288c5d50bdf999ca2e572240966d669b",
            files: vec![ModelFile {
                filename: "NuExtract3-Q4_K_M.gguf",
                remote_path: "NuExtract3-Q4_K_M.gguf",
                sha1: "7ee3c0ee9e5699a4391624ae758487f583f73b3242aa4e73dc2bb33e508d703e",
            }],
            subdirectory: Some("nuextract3"),
        }),

        // ── LLM ───────────────────────────────────────────────────────────────
        // SHA-256 sourced from HuggingFace LFS metadata (lfs.oid).
        // FlowScribe 350M: Granite 4.0 H 350M fine-tune, Q8_0.
        "flowscribe-350m" => Some(ModelConfig {
            repo: "Abdullahu5mani/FlowScribe-350M-GGUF",
            branch: "367d945ec3a65d755546850204f604ad56da3b19",
            files: vec![ModelFile {
                filename: "flowscribe-350m-Q8_0.gguf",
                remote_path: "flowscribe-350m-Q8_0.gguf",
                sha1: "7fff9f2f75b690ce420fc714cd4564b3a9d094137bc51c4d2eae054c1b0c7e9d",
            }],
            subdirectory: Some("flowscribe_350m"),
        }),
        // FlowScribe v3 (Qwen3.5-0.8B, F16), replaced by the 350M model; still
        // used and deletable where installed.
        "flowscribe-qwen3.5-0.8b-v3" => Some(ModelConfig {
            repo: "Abdullahu5mani/flowscribe-qwen3.5-0.8b-v3",
            branch: "14c78821d7ce37cdc57672b7993888b6da53303c",
            files: vec![ModelFile {
                filename: "flowscribe-v3-f16.gguf",
                remote_path: "flowscribe-v3-f16.gguf",
                sha1: "56b813fa3572279edef6da6d2e6bce492548d99e894cdef379ff5924ce5b345d",
            }],
            subdirectory: Some("flowscribe_v3"),
        }),

        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantized_gguf_models_have_pinned_downloads() {
        for (id, repo) in [
            (
                "cohere-transcribe-2.0-nano",
                "handy-computer/cohere-transcribe-2.0-nano-gguf",
            ),
            ("cohere-transcribe-2.0", "handy-computer/cohere-transcribe-2.0-gguf"),
        ] {
            let config = get_model_config(id).expect("GGUF registry entry");
            assert_eq!(config.repo, repo);
            assert_eq!(config.subdirectory, Some(id));
            assert_eq!(config.files.len(), 1);
            assert!(config.files[0].filename.ends_with("-Q8_0.gguf"));
            assert_eq!(config.files[0].sha1.len(), 64);
        }
    }

    #[test]
    fn unquantized_gguf_models_have_pinned_downloads() {
        for (id, repo) in [
            (
                "granite-speech-5-nc",
                "handy-computer/granite-speech-5.0-470m-turboctc-nc-gguf",
            ),
            (
                "granite-speech-5",
                "handy-computer/granite-speech-5.0-470m-turboctc-gguf",
            ),
        ] {
            let config = get_model_config(id).expect("GGUF registry entry");
            assert_eq!(config.repo, repo);
            assert_eq!(config.subdirectory, Some(id));
            assert_eq!(config.files.len(), 1);
            assert!(config.files[0].filename.ends_with("-F16.gguf"));
            assert_eq!(config.files[0].sha1.len(), 64);
        }
    }
}

#[cfg(test)]
mod ane_tests {
    use super::*;

    /// Full-precision Whisper models must bundle the ANE encoder so one
    /// click downloads both the weights and the `.mlmodelc` companion.
    const ANE_BUNDLED: &[(&str, &str, &str)] = &[
        ("whisper-tiny", "ggml-tiny.bin", "ggml-tiny-encoder.mlmodelc"),
        ("whisper-tiny-en", "ggml-tiny.en.bin", "ggml-tiny.en-encoder.mlmodelc"),
        ("whisper-base", "ggml-base.bin", "ggml-base-encoder.mlmodelc"),
        ("whisper-base-en", "ggml-base.en.bin", "ggml-base.en-encoder.mlmodelc"),
        ("whisper-small", "ggml-small.bin", "ggml-small-encoder.mlmodelc"),
        (
            "whisper-small-en",
            "ggml-small.en.bin",
            "ggml-small.en-encoder.mlmodelc",
        ),
        ("whisper-medium", "ggml-medium.bin", "ggml-medium-encoder.mlmodelc"),
        (
            "whisper-medium-en",
            "ggml-medium.en.bin",
            "ggml-medium.en-encoder.mlmodelc",
        ),
        (
            "whisper-large-v3",
            "ggml-large-v3.bin",
            "ggml-large-v3-encoder.mlmodelc",
        ),
        (
            "whisper-large-v3-turbo",
            "ggml-large-v3-turbo.bin",
            "ggml-large-v3-turbo-encoder.mlmodelc",
        ),
    ];

    #[test]
    fn full_precision_whisper_models_bundle_coreml_encoder() {
        for (model_id, bin, encoder_dir) in ANE_BUNDLED {
            let config = get_model_config(model_id).expect("ANE-capable registry entry");
            assert_eq!(config.files.len(), 2, "missing companion for {model_id}");
            let weight = &config.files[0];
            assert_eq!(weight.filename, *bin);
            assert!(weight.remote_path.ends_with(".bin"));
            let encoder = &config.files[1];
            assert_eq!(encoder.filename, *encoder_dir);
            assert!(
                encoder.remote_path.ends_with(".mlmodelc.zip"),
                "encoder must be a zip archive for {model_id}"
            );
            assert!(is_coreml_bundle_file(encoder.filename, encoder.remote_path));
            // Both artifacts are checksum-pinned so a truncated download
            // surfaces as a clear failure, not garbled audio.
            for file in &config.files {
                assert_eq!(file.sha1.len(), 64, "unpinned hash for {model_id}");
                assert!(file.sha1.bytes().all(|b| b.is_ascii_hexdigit()));
            }
        }
    }

    #[test]
    fn quantized_whisper_models_stay_single_file() {
        for model_id in [
            "whisper-tiny-q5_1",
            "whisper-base-q5_1",
            "whisper-small-q5_1",
            "whisper-medium-q5_0",
            "whisper-large-v3-turbo-q5_0",
        ] {
            let config = get_model_config(model_id).expect("quantized registry entry");
            assert_eq!(config.files.len(), 1, "{model_id} must not auto-pull ANE bundle");
            assert!(!is_coreml_bundle_file(
                config.files[0].filename,
                config.files[0].remote_path
            ));
        }
    }

    #[test]
    fn coreml_bundle_detection_matches_naming_convention() {
        assert!(is_coreml_bundle_file(
            "ggml-small-encoder.mlmodelc",
            "ggml-small-encoder.mlmodelc.zip"
        ));
        assert!(!is_coreml_bundle_file("ggml-small.bin", "ggml-small.bin"));
    }
}

#[cfg(test)]
mod model_page_tests {
    use super::*;
    #[test]
    fn model_pages_point_at_the_repository_not_a_file() {
        assert_eq!(
            model_page_url("nuextract3-4b-q4").as_deref(),
            Some("https://huggingface.co/numind/NuExtract3-GGUF")
        );
        assert_eq!(
            model_page_url("whisper-small").as_deref(),
            Some("https://huggingface.co/ggerganov/whisper.cpp")
        );
        assert_eq!(
            model_page_url(SPEAKER_MODEL_ID).as_deref(),
            Some("https://huggingface.co/csukuangfj/speaker-embedding-models")
        );
        assert_eq!(model_page_url("no-such-model"), None);
        for url in get_model_page_urls(vec!["granite-speech-5-nc".into(), "cohere-transcribe-2.0-nano".into()]).values()
        {
            assert!(!url.contains("/resolve/") && !url.ends_with(".gguf"), "{url}");
        }
    }
}

#[cfg(test)]
mod path_safety_tests {
    use super::*;

    /// Every registered model, by id: the names the frontend downloads.
    const IDS: &[&str] = &[
        "cohere-transcribe-2.0",
        "cohere-transcribe-2.0-nano",
        "flowscribe-350m",
        "flowscribe-qwen3.5-0.8b-v3",
        "granite-speech-5-nc",
        "nuextract3-4b-q4",
        "taurscribe-actions-4b-q4",
        "whisper-base",
        "whisper-base-coreml",
        "whisper-base-en",
        "whisper-base-en-coreml",
        "whisper-base-en-q5_1",
        "whisper-base-en-q8_0",
        "whisper-base-q5_1",
        "whisper-base-q8_0",
        "whisper-large-v1",
        "whisper-large-v2",
        "whisper-large-v2-q5_0",
        "whisper-large-v2-q8_0",
        "whisper-large-v3",
        "whisper-large-v3-coreml",
        "whisper-large-v3-q5_0",
        "whisper-large-v3-turbo",
        "whisper-large-v3-turbo-coreml",
        "whisper-large-v3-turbo-q5_0",
        "whisper-large-v3-turbo-q8_0",
        "whisper-medium",
        "whisper-medium-coreml",
        "whisper-medium-en",
        "whisper-medium-en-coreml",
        "whisper-medium-en-q5_0",
        "whisper-medium-en-q8_0",
        "whisper-medium-q5_0",
        "whisper-medium-q8_0",
        "whisper-small",
        "whisper-small-coreml",
        "whisper-small-en",
        "whisper-small-en-coreml",
        "whisper-small-en-q5_1",
        "whisper-small-en-q8_0",
        "whisper-small-q5_1",
        "whisper-small-q8_0",
        "whisper-tiny",
        "whisper-tiny-coreml",
        "whisper-tiny-en",
        "whisper-tiny-en-coreml",
        "whisper-tiny-en-q5_1",
        "whisper-tiny-en-q8_0",
        "whisper-tiny-q5_1",
        "whisper-tiny-q8_0",
    ];

    #[test]
    fn every_model_download_stays_inside_the_models_folder_and_is_hash_checked() {
        let extra = [SPEAKER_MODEL_ID, DIARIZATION_MODEL_ID];
        for id in IDS.iter().chain(extra.iter()) {
            let config = get_model_config(id).unwrap_or_else(|| panic!("{id} is registered"));
            if let Some(sub) = config.subdirectory {
                assert!(
                    !sub.contains("..") && !sub.starts_with('/') && !sub.contains('\\'),
                    "{id}: folder {sub}"
                );
            }
            for file in &config.files {
                assert!(!file.filename.contains(".."), "{id}: file {}", file.filename);
                assert!(!file.filename.starts_with('/'), "{id}: file {}", file.filename);
                assert!(
                    matches!(file.sha1.len(), 40 | 64) && file.sha1.bytes().all(|b| b.is_ascii_hexdigit()),
                    "{id}: {} has no usable checksum",
                    file.filename
                );
            }
        }
    }
}

#[cfg(test)]
mod catalog_tests {
    use super::*;

    /// The list Settings shows; see src/settings/types.ts.
    const CATALOG: &str = include_str!("../../../../src/models/modelCatalog.json");

    fn catalog_ids() -> Vec<String> {
        let entries: Vec<serde_json::Value> = serde_json::from_str(CATALOG).unwrap();
        entries
            .iter()
            .map(|entry| entry["id"].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn every_model_settings_offers_can_be_downloaded() {
        let ids = catalog_ids();
        assert!(ids.len() > 30);
        let missing: Vec<_> = ids.iter().filter(|id| get_model_config(id).is_none()).collect();
        assert!(missing.is_empty(), "not in the download registry: {missing:?}");
    }

    #[test]
    fn no_model_is_listed_twice_and_the_speaker_models_are_listed() {
        let ids = catalog_ids();
        let unique: std::collections::HashSet<_> = ids.iter().collect();
        assert_eq!(unique.len(), ids.len());
        for id in [SPEAKER_MODEL_ID, DIARIZATION_MODEL_ID] {
            assert!(ids.iter().any(|listed| listed == id), "{id} is missing from Settings");
        }
    }

    #[test]
    fn every_download_is_pinned_to_a_commit() {
        for id in catalog_ids() {
            let branch = get_model_config(&id).unwrap().branch;
            assert!(
                branch.len() == 40 && branch.chars().all(|c| c.is_ascii_hexdigit()),
                "{id}: {branch}"
            );
        }
    }

    /// Asks Hugging Face for every file's checksum: run it before a release.
    #[test]
    #[ignore = "needs the internet"]
    fn every_download_still_matches_its_checksum() {
        let mut wrong = Vec::new();
        for id in catalog_ids() {
            let config = get_model_config(&id).unwrap();
            for file in &config.files {
                let url = format!(
                    "https://huggingface.co/{}/resolve/{}/{}",
                    config.repo, config.branch, file.remote_path
                );
                let head = std::process::Command::new("curl")
                    .args(["-sI", "-m", "30", &url])
                    .output()
                    .unwrap();
                if !String::from_utf8_lossy(&head.stdout).contains(file.sha1) {
                    wrong.push(format!("{id}: {url}"));
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }
}
