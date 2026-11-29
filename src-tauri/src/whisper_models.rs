//! Whisper model files on disk, and the language the decoder is told.
use super::ModelInfo;

/// Language passed to the decoder, from Settings → Models → Spoken language.
pub(super) fn decode_language(model_id: Option<&str>) -> Option<String> {
    decode_language_with(model_id, language_setting().as_deref())
}

/// English-only models (`*.en`) are always told the speech is English. For
/// multilingual models `setting` is a Whisper code ("de"), "system" (the OS
/// language, detecting only when Whisper doesn't know it), or "auto"/unset:
/// detect on every chunk. Unset means detect so existing installs keep the
/// behaviour they had: someone who picked a multilingual model to dictate
/// Spanish on an English computer must not suddenly get English output.
pub(super) fn decode_language_with(model_id: Option<&str>, setting: Option<&str>) -> Option<String> {
    if model_id.is_some_and(|id| id.contains(".en")) {
        return Some("en".into());
    }
    match setting.map(str::trim) {
        Some("system") => system_language().map(str::to_string),
        Some(code) if !code.is_empty() && code != "auto" => whisper_language_of_locale(code),
        _ => None,
    }
}

/// The `whisper_language` value the frontend saves in settings.json.
pub(super) fn language_setting() -> Option<String> {
    crate::mcp_server::read_settings()?
        .get("whisper_language")?
        .as_str()
        .map(str::to_string)
}

/// The system language as a Whisper language code, looked up once.
pub(super) fn system_language() -> Option<&'static str> {
    static LANGUAGE: std::sync::OnceLock<Option<&'static str>> = std::sync::OnceLock::new();
    *LANGUAGE.get_or_init(|| {
        let code = whisper_language_of_locale(&system_locale()?)?;
        Some(Box::leak(code.into_boxed_str()))
    })
}

/// "de-DE" / "pt_BR.UTF-8" / "zh-Hans-CN" → "de" / "pt" / "zh", if Whisper knows it.
pub(super) fn whisper_language_of_locale(locale: &str) -> Option<String> {
    let code = locale.split(['-', '_', '.', '@']).next()?.trim().to_ascii_lowercase();
    if code.is_empty() || !code.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    whisper_rs::get_lang_id(&code)?;
    Some(code)
}

/// The user's preferred language/locale name from the OS.
#[cfg(target_os = "macos")]
pub(super) fn system_locale() -> Option<String> {
    use core_foundation::array::{CFArray, CFArrayRef};
    use core_foundation::base::TCFType;
    use core_foundation::string::CFString;
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFLocaleCopyPreferredLanguages() -> CFArrayRef;
    }
    let languages = unsafe { CFLocaleCopyPreferredLanguages() };
    if languages.is_null() {
        return None;
    }
    let languages: CFArray<CFString> = unsafe { CFArray::wrap_under_create_rule(languages) };
    let first = languages.get(0).map(|s| s.to_string());
    first
}

#[cfg(windows)]
pub(super) fn system_locale() -> Option<String> {
    use windows::Win32::Globalization::GetUserDefaultLocaleName;
    let mut buf = [0u16; 85]; // LOCALE_NAME_MAX_LENGTH
    let len = unsafe { GetUserDefaultLocaleName(&mut buf) };
    (len > 1).then(|| String::from_utf16_lossy(&buf[..len as usize - 1]))
}

#[cfg(not(any(target_os = "macos", windows)))]
pub(super) fn system_locale() -> Option<String> {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .find(|v| !v.trim().is_empty())
}


// Whisper consumes a small prompt window; retaining an entire meeting wastes
// memory and repeatedly tokenizes text that cannot enter that window.
pub(super) fn retain_prompt_tail(text: &mut String) {
    const MAX_BYTES: usize = 1024;
    if text.len() <= MAX_BYTES {
        return;
    }
    let mut start = text.len() - MAX_BYTES;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    if let Some(space) = text[start..].find(char::is_whitespace) {
        start += space + text[start + space..].chars().next().unwrap().len_utf8();
    }
    text.drain(..start);
}

impl super::WhisperManager {
    /// Helper: Find the folder where models are stored (AppData/Local/Taurscribe/models)
    pub(super) fn get_models_dir() -> Result<std::path::PathBuf, String> {
        crate::utils::get_models_dir()
    }

    /// The weights file for a Whisper model id ("tiny.en" → ggml-tiny.en.bin),
    /// or the error a load would give when it isn't on disk. A Settings
    /// catalog id ("whisper-tiny-en") is accepted too.
    pub fn model_file_in(models_dir: &std::path::Path, model_id: &str) -> Result<std::path::PathBuf, String> {
        let id = crate::commands::model_registry::whisper_list_id(model_id).unwrap_or_else(|| model_id.to_string());
        let file_name = format!("ggml-{}.bin", id);
        let path = models_dir.join(&file_name);
        if !path.exists() {
            return Err(format!(
                "The Whisper model file '{}' isn't downloaded. Download a speech model in Settings → Models.",
                file_name
            ));
        }
        Ok(path)
    }

    /// The models folder's weights file for `model_id` (see `model_file_in`).
    pub fn model_file(model_id: &str) -> Result<std::path::PathBuf, String> {
        Self::model_file_in(&Self::get_models_dir()?, model_id)
    }

    /// List all the models found in the models folder
    pub fn list_available_models() -> Result<Vec<ModelInfo>, String> {
        let models_dir = Self::get_models_dir()?; // Find the directory
        let mut models = Vec::new(); // List to hold our findings

        // Read all files in that directory
        let entries = std::fs::read_dir(&models_dir).map_err(|e| format!("Failed to read models directory: {}", e))?;

        for entry in entries {
            let entry = entry.map_err(|e| format!("Failed to read entry: {}", e))?;
            let path = entry.path();

            if path.is_file() {
                // Get the filename (e.g. "ggml-tiny.bin")
                if let Some(file_name) = path.file_name().and_then(|n| n.to_str()) {
                    // Filter: Must start with ggml-, end with .bin, and NOT be silero (VAD)
                    if file_name.starts_with("ggml-") && file_name.ends_with(".bin") && !file_name.contains("silero") {
                        // Calculate file size in MB
                        let size_bytes = path.metadata().map(|m| m.len()).unwrap_or(0);
                        let size_mb = size_bytes as f32 / (1024.0 * 1024.0);

                        // Extract the "ID" from the filename
                        // e.g. "ggml-tiny.en.bin" -> "tiny.en"
                        let id = file_name
                            .trim_start_matches("ggml-")
                            .trim_end_matches(".bin")
                            .to_string();

                        // Create a formatted nice name
                        let display_name = Self::format_model_name(&id);

                        // Check whether a matching CoreML encoder bundle is present.
                        // Convention: ggml-{stem}-encoder.mlmodelc  (directory)
                        // Strip any quantization suffix (e.g. "-q5_1", "-q5_0", "-q4_0")
                        // so that "small.en-q5_1" looks for "ggml-small.en-encoder.mlmodelc",
                        // not the non-existent "ggml-small.en-q5_1-encoder.mlmodelc".
                        let base_id = if let Some(pos) = id.find("-q") { &id[..pos] } else { &id };
                        let encoder_dir_name = format!("ggml-{}-encoder.mlmodelc", base_id);
                        let has_coreml = models_dir.join(&encoder_dir_name).is_dir();

                        // Add to our list
                        models.push(ModelInfo {
                            id,
                            display_name,
                            file_name: file_name.to_string(),
                            size_mb,
                            has_coreml,
                        });
                    }
                }
            }
        }

        // Sort the list by size (smallest models first)
        models.sort_by(|a, b| a.size_mb.total_cmp(&b.size_mb));

        Ok(models)
    }

    /// Helper: Turn a kryptic ID like "tiny.en-q5_1" into "Tiny English (Q5_1)"
    pub(super) fn format_model_name(id: &str) -> String {
        // 1. Determine size. Unknown files keep their raw ID: a language suffix
        // alone (" Multilingual") would not tell the user which file it is.
        let size = if id.contains("tiny") {
            "Tiny"
        } else if id.contains("base") {
            "Base"
        } else if id.contains("small") {
            "Small"
        } else if id.contains("medium") {
            "Medium"
        } else if id.contains("large-v3-turbo") {
            "Large V3 Turbo"
        } else if id.contains("large-v3") {
            "Large V3"
        } else if id.contains("large-v2") {
            "Large V2"
        } else if id.contains("large-v1") {
            "Large V1"
        } else if id.contains("large") {
            "Large"
        } else {
            return id.to_string();
        };
        let mut name = size.to_string();

        // 2. Determine Language
        if id.contains(".en") {
            name.push_str(" English");
        } else {
            name.push_str(" Multilingual");
        }

        // 3. Determine Quality/Compression (Quantization)
        if id.contains("q5_0") {
            name.push_str(" (Q5_0)");
        } else if id.contains("q5_1") {
            name.push_str(" (Q5_1)");
        } else if id.contains("q8_0") {
            name.push_str(" (Q8_0)");
        }

        name
    }

}

#[cfg(test)]
mod tests {
    use super::super::WhisperManager;

    #[test]
    fn model_names_describe_size_language_and_quantization() {
        assert_eq!(WhisperManager::format_model_name("tiny.en-q5_1"), "Tiny English (Q5_1)");
        assert_eq!(WhisperManager::format_model_name("base"), "Base Multilingual");
        assert_eq!(
            WhisperManager::format_model_name("medium.en-q5_0"),
            "Medium English (Q5_0)"
        );
        assert_eq!(
            WhisperManager::format_model_name("large-v3-turbo-q8_0"),
            "Large V3 Turbo Multilingual (Q8_0)"
        );
        assert_eq!(WhisperManager::format_model_name("large-v3"), "Large V3 Multilingual");
        assert_eq!(WhisperManager::format_model_name("large-v2"), "Large V2 Multilingual");
    }

    #[test]
    fn unknown_model_files_keep_their_id() {
        assert_eq!(WhisperManager::format_model_name("custom-finetune"), "custom-finetune");
        assert_eq!(WhisperManager::format_model_name(""), "");
    }

    #[test]
    fn long_multilingual_meeting_keeps_only_recent_decoder_context() {
        let mut text = "日本語の発言 hello ".repeat(10000);
        text.push_str("the final commitment");
        super::retain_prompt_tail(&mut text);
        assert!(text.len() <= 1024);
        assert!(text.ends_with("the final commitment"));
    }
}
