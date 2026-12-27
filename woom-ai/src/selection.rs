//! Public model IDs resolve only to operator-configured providers.
use crate::{CaptionSttProvider, Config};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const SELECTION_HEADER: &str = "x-woom-ai-selection";
pub const VERSION_HEADER: &str = "x-woom-ai-config-version";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Selection {
    pub realtime_asr: String,
    pub correction: String,
    pub translation: String,
    pub transcription: String,
    pub minutes: String,
    pub cleanup: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelOption {
    pub id: String,
    pub label: String,
}
pub type Catalog = BTreeMap<String, Vec<ModelOption>>;

impl Selection {
    pub fn for_feature(&self, feature: &str) -> Self {
        let mut selected = Self::default();
        match feature {
            "realtime_asr" => {
                selected.realtime_asr = self.realtime_asr.clone();
                selected.correction = self.correction.clone();
            }
            "translation" => selected.translation = self.translation.clone(),
            "transcription" => selected.transcription = self.transcription.clone(),
            "minutes" => selected.minutes = self.minutes.clone(),
            "cleanup" => selected.cleanup = self.cleanup.clone(),
            _ => {}
        }
        selected
    }

    pub fn validate(&self, catalog: &Catalog) -> Result<(), String> {
        for (stage, id) in [
            ("realtimeAsr", &self.realtime_asr),
            ("correction", &self.correction),
            ("translation", &self.translation),
            ("transcription", &self.transcription),
            ("minutes", &self.minutes),
            ("cleanup", &self.cleanup),
        ] {
            if !id.is_empty()
                && !catalog
                    .get(stage)
                    .is_some_and(|options| options.iter().any(|o| &o.id == id))
            {
                return Err(format!("model unavailable for {stage}"));
            }
        }
        Ok(())
    }
}

impl Config {
    fn local_corrector(&self) -> Option<String> {
        [&self.corrector_url, &self.corrector_fallback_url]
            .into_iter()
            .flatten()
            .find(|url| url.as_str() != "qwen")
            .cloned()
    }
    pub fn catalog(&self) -> Catalog {
        let mut result = Catalog::new();
        for stage in [
            "realtimeAsr",
            "correction",
            "translation",
            "transcription",
            "minutes",
            "cleanup",
        ] {
            result.insert(stage.into(), Vec::new());
        }
        let mut add = |stage: &str, id: &str, label: String| {
            result.get_mut(stage).unwrap().push(ModelOption {
                id: id.into(),
                label,
            });
        };
        let streaming = if self.caption_stt_provider == CaptionSttProvider::Sherpa {
            self.local_asr_model.clone()
        } else if self.qwen_url.is_some() {
            self.realtime_asr_model.clone()
        } else if self.caption_stt_fallback_ws_url.is_some() {
            self.local_asr_model.clone()
        } else {
            "Off".into()
        };
        let correction = match self.corrector_url.as_deref() {
            None => "Off".into(),
            Some("qwen") => self.caption_correction_model.clone(),
            Some(_) => self.local_correction_model.clone(),
        };
        let text = self
            .ollama_model
            .as_ref()
            .or(self.minutes_model.as_ref())
            .or(self
                .minutes_fallback_model
                .as_ref()
                .filter(|_| self.minutes_fallback_api_key.is_some()))
            .cloned()
            .unwrap_or_else(|| "Off".into());
        for (stage, label) in [
            ("realtimeAsr", streaming),
            ("correction", correction),
            (
                "translation",
                self.ollama_model.clone().unwrap_or_else(|| {
                    if self.qwen_url.is_some() {
                        self.translation_model.clone()
                    } else if self.deepseek_api_key.is_some() {
                        "deepseek-chat".into()
                    } else {
                        "Off".into()
                    }
                }),
            ),
            (
                "transcription",
                if self.qwen_url.is_some() {
                    self.asr_model.clone()
                } else if self.deepseek_api_key.is_some() {
                    "deepseek-asr".into()
                } else {
                    "Off".into()
                },
            ),
            ("minutes", text.clone()),
            ("cleanup", text),
        ] {
            add(stage, "", label);
        }
        add("correction", "off", "Off".into());
        if self.qwen_url.is_some() {
            add(
                "realtimeAsr",
                "qwen",
                format!("Qwen · {}", self.realtime_asr_model),
            );
            add(
                "correction",
                "qwen",
                format!("Qwen · {}", self.caption_correction_model),
            );
            add(
                "translation",
                "qwen",
                format!("Qwen · {}", self.translation_model),
            );
            add(
                "transcription",
                "qwen",
                format!("Qwen · {}", self.asr_model),
            );
        }
        if self.caption_stt_fallback_ws_url.is_some() {
            add(
                "realtimeAsr",
                "local",
                format!("Local · {}", self.local_asr_model),
            );
        }
        if self.local_corrector().is_some() {
            add(
                "correction",
                "local",
                format!("Local · {}", self.local_correction_model),
            );
        }
        if self.deepseek_api_key.is_some() {
            add("translation", "deepseek", "DeepSeek · deepseek-chat".into());
            add(
                "transcription",
                "deepseek",
                "DeepSeek · deepseek-asr".into(),
            );
        }
        for stage in ["minutes", "cleanup"] {
            if let (Some(_), Some(model)) = (&self.minutes_url, &self.minutes_model) {
                add(stage, "primary", model.clone());
            }
            if self.minutes_fallback_api_key.is_some() && self.minutes_fallback_url.is_some() {
                if let Some(model) = &self.minutes_fallback_model {
                    add(stage, "secondary", model.clone());
                }
            }
            if let (Some(_), Some(model)) = (&self.ollama_url, &self.ollama_model) {
                add(stage, "ollama", format!("Ollama · {model}"));
            }
        }
        result
    }
    pub(crate) fn select_speech(&mut self, s: &Selection) {
        match s.realtime_asr.as_str() {
            "qwen" => {
                self.caption_stt_provider = CaptionSttProvider::Qwen;
                self.caption_stt_fallback_ws_url = None;
            }
            "local" => self.caption_stt_provider = CaptionSttProvider::Sherpa,
            _ => {}
        }
        match s.correction.as_str() {
            "off" => self.corrector_url = None,
            "qwen" => self.corrector_url = Some("qwen".into()),
            "local" => self.corrector_url = self.local_corrector(),
            _ => {}
        }
        if !s.correction.is_empty() {
            self.corrector_fallback_url = None;
        }
    }
    pub(crate) fn select_text(&mut self, id: &str) {
        if id.is_empty() {
            return;
        }
        if id != "ollama" {
            self.ollama_url = None;
            self.ollama_model = None;
        }
        match id {
            "secondary" => {
                self.minutes_url = self.minutes_fallback_url.clone();
                self.minutes_model = self.minutes_fallback_model.clone();
                self.minutes_api_key = self.minutes_fallback_api_key.clone();
            }
            "qwen" => {
                self.minutes_url = self.qwen_url.clone();
                self.minutes_model = Some(self.translation_model.clone());
                self.minutes_api_key = self.qwen_api_key.clone();
            }
            "deepseek" => {
                self.minutes_url = self.deepseek_url.clone();
                self.minutes_model = Some("deepseek-chat".into());
                self.minutes_api_key = self.deepseek_api_key.clone();
            }
            "ollama" => self.minutes_url = None,
            _ => {}
        }
        self.minutes_fallback_url = None;
        self.minutes_fallback_api_key = None;
    }
}
