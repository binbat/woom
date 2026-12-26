use super::server::Event;
use anyhow::{Context, Result};
use sherpa_onnx::{OfflineRecognizer, OnlineRecognizer, OnlineStream};
use std::sync::Arc;

pub trait StreamingModel: Send + Sync {
    fn name(&self) -> String {
        "local-streaming-asr".into()
    }
    fn create_stream(&self) -> Box<dyn RecognitionStream>;
}

pub trait RecognitionStream: Send {
    fn recognize(&mut self, samples: &[f32], finished: bool) -> Vec<Event>;
}

pub trait CorrectionModel: Send + Sync {
    fn name(&self) -> String {
        "local-corrector".into()
    }
    fn transcribe(&self, samples: &[f32]) -> Result<String>;
}

pub struct SherpaStreaming(pub Arc<OnlineRecognizer>);

impl StreamingModel for SherpaStreaming {
    fn name(&self) -> String {
        std::env::var("LOCAL_ASR_MODEL").unwrap_or_else(|_| {
            std::env::var("SHERPA_MODEL_DIR")
                .ok()
                .and_then(|p| {
                    std::path::Path::new(&p)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                })
                .unwrap_or_else(|| "zipformer".into())
        })
    }
    fn create_stream(&self) -> Box<dyn RecognitionStream> {
        Box::new(SherpaStream {
            stream: self.0.create_stream(),
            recognizer: self.0.clone(),
            last_partial: String::new(),
        })
    }
}

struct SherpaStream {
    // Drop the stream before its recognizer.
    stream: OnlineStream,
    recognizer: Arc<OnlineRecognizer>,
    last_partial: String,
}

impl RecognitionStream for SherpaStream {
    fn recognize(&mut self, samples: &[f32], finished: bool) -> Vec<Event> {
        self.stream.accept_waveform(16_000, samples);
        if finished {
            self.stream.input_finished();
        }
        while self.recognizer.is_ready(&self.stream) {
            self.recognizer.decode(&self.stream);
        }
        let text = self
            .recognizer
            .get_result(&self.stream)
            .map(|x| x.text.trim().to_string())
            .unwrap_or_default();
        let endpoint = self.recognizer.is_endpoint(&self.stream);
        if finished || endpoint {
            self.recognizer.reset(&self.stream);
            self.last_partial.clear();
            if text.is_empty() {
                Vec::new()
            } else {
                vec![Event::Final { text }]
            }
        } else if !text.is_empty() && text != self.last_partial {
            self.last_partial = text.clone();
            vec![Event::Partial { text }]
        } else {
            Vec::new()
        }
    }
}

pub struct SherpaCorrection(pub OfflineRecognizer);

impl CorrectionModel for SherpaCorrection {
    fn name(&self) -> String {
        std::env::var("LOCAL_CORRECTION_MODEL").unwrap_or_else(|_| "paraformer-zh".into())
    }
    fn transcribe(&self, samples: &[f32]) -> Result<String> {
        let stream = self.0.create_stream();
        stream.accept_waveform(16_000, samples);
        self.0.decode(&stream);
        Ok(stream
            .get_result()
            .context("missing Paraformer result")?
            .text
            .trim()
            .to_string())
    }
}
