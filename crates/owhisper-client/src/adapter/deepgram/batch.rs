use std::path::{Path, PathBuf};

use owhisper_interface::ListenParams;
use owhisper_interface::batch::{
    Alternatives as BatchAlternatives, Channel as BatchChannel, Response as BatchResponse,
    Results as BatchResults, Word as BatchWord,
};
use serde::Deserialize;

use crate::adapter::deepgram_compat::build_batch_url;
use crate::adapter::http::{mime_type_from_extension, streaming_file_body};
use crate::adapter::{BatchFuture, BatchSttAdapter, ClientWithMiddleware};
use crate::error::Error;

use super::{
    DeepgramAdapter, keywords::DeepgramKeywordStrategy, language::DeepgramLanguageStrategy,
};

impl BatchSttAdapter for DeepgramAdapter {
    fn provider_name(&self) -> &'static str {
        "deepgram"
    }

    fn is_supported_languages(
        &self,
        languages: &[anlg_language::Language],
        model: Option<&str>,
    ) -> bool {
        DeepgramAdapter::is_supported_languages_batch(languages, model)
    }

    fn transcribe_file<'a, P: AsRef<Path> + Send + 'a>(
        &'a self,
        client: &'a ClientWithMiddleware,
        api_base: &'a str,
        api_key: &'a str,
        params: &'a ListenParams,
        file_path: P,
    ) -> BatchFuture<'a> {
        let path = file_path.as_ref().to_path_buf();
        Box::pin(do_transcribe_file(client, api_base, api_key, params, path))
    }
}

async fn do_transcribe_file(
    client: &ClientWithMiddleware,
    api_base: &str,
    api_key: &str,
    params: &ListenParams,
    file_path: PathBuf,
) -> Result<BatchResponse, Error> {
    let content_type = mime_type_from_extension(&file_path);
    let (audio_body, content_length) = streaming_file_body(&file_path).await?;

    let url = build_batch_url(
        api_base,
        params,
        &DeepgramLanguageStrategy,
        &DeepgramKeywordStrategy,
    );
    let (url, cloudflare) = match cloudflare_run_url(&url) {
        Some(url) => (url, true),
        None => (url, false),
    };

    let mut request = client
        .post(url)
        .header("Accept", "application/json")
        .header("Content-Type", content_type)
        .header("Content-Length", content_length.to_string())
        .body(audio_body);
    let api_key = api_key.trim();
    if !api_key.is_empty() {
        let scheme = if cloudflare { "Bearer" } else { "Token" };
        request = request.header("Authorization", format!("{scheme} {api_key}"));
    }
    let response = request.send().await?;

    let status = response.status();
    if status.is_success() {
        let legacy: DeepgramBatchResponse = if cloudflare {
            // Workers AI wraps the Deepgram payload as {"result": {...}}.
            let envelope: CloudflareEnvelope = response.json().await?;
            envelope.result
        } else {
            response.json().await?
        };
        Ok(convert_response(legacy))
    } else {
        Err(Error::UnexpectedStatus {
            status,
            body: crate::adapter::http::error_body(response).await,
        })
    }
}

#[derive(Debug, Deserialize)]
struct CloudflareEnvelope {
    result: DeepgramBatchResponse,
}

/// Workers AI serves Deepgram models at `/accounts/<id>/ai/run/@cf/deepgram/<model>`, not `/listen`.
/// Returns that URL (model moved from the query into the path) when `url` points at api.cloudflare.com.
pub(super) fn cloudflare_run_url(url: &url::Url) -> Option<url::Url> {
    if url.host_str() != Some("api.cloudflare.com") {
        return None;
    }
    let path = url.path();
    let prefix = &path[..path.find("/ai").map(|i| i + 3)?];
    let model = url
        .query_pairs()
        .find(|(k, _)| k == "model")
        .map(|(_, v)| v.into_owned())
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| "nova-3".to_string());
    let model = if model.starts_with("@cf/") {
        model
    } else {
        format!("@cf/deepgram/{model}")
    };

    let mut out = url.clone();
    out.set_path(&format!("{prefix}/run/{model}"));
    let rest: Vec<(String, String)> = url
        .query_pairs()
        // Workers AI rejects keyterm prompting for Nova-3 (error 8007).
        .filter(|(k, _)| !matches!(k.as_ref(), "model" | "keyterm" | "keywords"))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    out.set_query(None);
    if !rest.is_empty() {
        out.query_pairs_mut().extend_pairs(rest);
    }
    Some(out)
}

#[derive(Debug, Deserialize)]
struct DeepgramBatchResponse {
    #[serde(default)]
    metadata: serde_json::Value,
    results: DeepgramBatchResults,
}

#[derive(Debug, Deserialize)]
struct DeepgramBatchResults {
    channels: Vec<DeepgramBatchChannel>,
}

#[derive(Debug, Deserialize)]
struct DeepgramBatchChannel {
    alternatives: Vec<DeepgramBatchAlternatives>,
}

#[derive(Debug, Deserialize)]
struct DeepgramBatchAlternatives {
    transcript: String,
    confidence: f64,
    #[serde(default)]
    words: Vec<DeepgramBatchWord>,
}

#[derive(Debug, Deserialize)]
struct DeepgramBatchWord {
    word: String,
    start: f64,
    end: f64,
    confidence: f64,
    #[serde(default)]
    speaker: Option<usize>,
    #[serde(default)]
    punctuated_word: Option<String>,
}

fn convert_response(response: DeepgramBatchResponse) -> BatchResponse {
    let channels = response
        .results
        .channels
        .into_iter()
        .enumerate()
        .map(|(channel_idx, channel)| BatchChannel {
            alternatives: channel
                .alternatives
                .into_iter()
                .map(|alt| BatchAlternatives {
                    transcript: alt.transcript,
                    confidence: alt.confidence,
                    words: alt
                        .words
                        .into_iter()
                        .map(|word| BatchWord {
                            word: word.word,
                            start: word.start,
                            end: word.end,
                            confidence: word.confidence,
                            channel: channel_idx as i32,
                            speaker: word.speaker,
                            punctuated_word: word.punctuated_word,
                        })
                        .collect(),
                })
                .collect(),
        })
        .collect();

    BatchResponse {
        metadata: response.metadata,
        results: BatchResults { channels },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::deepgram_compat::{
        KeywordQueryStrategy, LanguageQueryStrategy, TranscriptionMode,
    };
    use url::UrlQuery;
    use url::form_urlencoded::Serializer;

    struct NoLanguageStrategy;

    impl LanguageQueryStrategy for NoLanguageStrategy {
        fn append_language_query<'a>(
            &self,
            _query_pairs: &mut Serializer<'a, UrlQuery>,
            _params: &ListenParams,
            _mode: TranscriptionMode,
        ) {
        }
    }

    struct NoKeywordStrategy;

    impl KeywordQueryStrategy for NoKeywordStrategy {
        fn append_keyword_query<'a>(
            &self,
            _query_pairs: &mut Serializer<'a, UrlQuery>,
            _params: &ListenParams,
        ) {
        }
    }

    #[test]
    fn preserves_channel_identity_for_multichannel_batch_words() {
        let response = DeepgramBatchResponse {
            metadata: serde_json::json!({ "channels": 2 }),
            results: DeepgramBatchResults {
                channels: vec![
                    DeepgramBatchChannel {
                        alternatives: vec![DeepgramBatchAlternatives {
                            transcript: "left".to_string(),
                            confidence: 0.9,
                            words: vec![DeepgramBatchWord {
                                word: "left".to_string(),
                                start: 0.0,
                                end: 1.0,
                                confidence: 0.9,
                                speaker: None,
                                punctuated_word: Some("left".to_string()),
                            }],
                        }],
                    },
                    DeepgramBatchChannel {
                        alternatives: vec![DeepgramBatchAlternatives {
                            transcript: "right".to_string(),
                            confidence: 0.8,
                            words: vec![DeepgramBatchWord {
                                word: "right".to_string(),
                                start: 0.0,
                                end: 1.0,
                                confidence: 0.8,
                                speaker: None,
                                punctuated_word: Some("right".to_string()),
                            }],
                        }],
                    },
                ],
            },
        };

        let converted = convert_response(response);

        assert_eq!(converted.results.channels.len(), 2);
        assert_eq!(
            converted.results.channels[0].alternatives[0].words[0].channel,
            0
        );
        assert_eq!(
            converted.results.channels[1].alternatives[0].words[0].channel,
            1
        );
    }

    #[test]
    fn batch_url_enables_multichannel_for_stereo_audio() {
        let params = ListenParams {
            channels: 2,
            ..Default::default()
        };

        let url = build_batch_url(
            "https://api.deepgram.com/v1",
            &params,
            &NoLanguageStrategy,
            &NoKeywordStrategy,
        );

        let query = url.query().unwrap_or_default();
        assert!(query.contains("multichannel=true"));
    }

    #[test]
    fn batch_url_uses_per_language_detect_language_params() {
        for (model, languages, expected) in [
            (
                None,
                vec![anlg_language::ISO639::En, anlg_language::ISO639::Pl],
                vec!["detect_language=en", "detect_language=pl"],
            ),
            (
                Some("nova-3"),
                vec![anlg_language::ISO639::En, anlg_language::ISO639::De],
                vec!["detect_language=en", "detect_language=de"],
            ),
        ] {
            let params = ListenParams {
                model: model.map(str::to_string),
                languages: languages.into_iter().map(Into::into).collect(),
                ..Default::default()
            };

            let url = build_batch_url(
                "https://api.deepgram.com/v1",
                &params,
                &DeepgramLanguageStrategy,
                &DeepgramKeywordStrategy,
            );

            let query = url.query().unwrap_or_default();
            for expected in expected {
                assert!(query.contains(expected));
            }
            assert!(!query.contains("detect_language=true"));
            assert!(!query.contains("language=multi"));
        }
    }
}

#[cfg(test)]
mod cloudflare_tests {
    use super::cloudflare_run_url;

    fn run(input: &str) -> Option<String> {
        cloudflare_run_url(&input.parse().unwrap()).map(|u| u.to_string())
    }

    #[test]
    fn rewrites_cloudflare_listen_to_run() {
        let base = "https://api.cloudflare.com/client/v4/accounts/abc";
        for tail in ["/ai/listen", "/ai/run/listen", "/ai/v1/listen"] {
            assert_eq!(
                run(&format!("{base}{tail}?model=nova-3&punctuate=true")).as_deref(),
                Some(&*format!("{base}/ai/run/@cf/deepgram/nova-3?punctuate=true")),
                "{tail}"
            );
        }
        assert_eq!(
            run(&format!("{base}/ai/listen?model=nova-3&keyterm=Netrix&keyterm=PIX&diarize=true")).as_deref(),
            Some(&*format!("{base}/ai/run/@cf/deepgram/nova-3?diarize=true"))
        );
        assert_eq!(
            run(&format!("{base}/ai/listen?model=%40cf%2Fdeepgram%2Fnova-3")).as_deref(),
            Some(&*format!("{base}/ai/run/@cf/deepgram/nova-3"))
        );
    }

    #[test]
    fn keeps_the_websocket_scheme() {
        assert_eq!(
            run("wss://api.cloudflare.com/client/v4/accounts/abc/ai/listen?model=nova-3&sample_rate=16000").as_deref(),
            Some("wss://api.cloudflare.com/client/v4/accounts/abc/ai/run/@cf/deepgram/nova-3?sample_rate=16000")
        );
    }

    #[test]
    fn leaves_other_hosts_alone() {
        assert_eq!(run("https://api.deepgram.com/v1/listen?model=nova-3"), None);
    }
}
