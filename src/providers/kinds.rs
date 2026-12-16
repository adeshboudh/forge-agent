//! Which listed models are worth offering to a coding agent.
//!
//! A provider's `/models` lists everything it hosts: Meta's catalogue has an
//! image generator (`muse-image-*`), a speech transcriber and a segmentation
//! model (`sam-*`) beside the text models, and OpenAI's has embeddings, TTS and
//! image models. None of those can run the agent loop, and the list says
//! nothing that tells them apart (Meta's documents only an id and `created`,
//! checked at ai.developer.meta.com/docs/models). The one signal left is the
//! family name inside the id.
//!
//! NAIVE: a name rule, not knowledge. It will miss a new family called
//! something unexpected (that model is simply listed, and `qualify` rejects it
//! when probed) and could hide a text model that happens to carry one of these
//! words. So it only decides what is *listed*: a hidden id typed exactly is
//! still accepted, and a model already proven on this machine is always shown.
//! What a text model can *do* (tool calling above all) is not read from the
//! name either; `qualify` asks the model, which is why "works here" exists.
//! Production harnesses read capability flags where a provider publishes them
//! (OpenRouter does: `supported_parameters` and `architecture`); we have not
//! wired that, and for Meta and OpenAI there is nothing to read.

/// Whole words (an id split on anything that is not a letter or digit) that
/// mark a model as not generating text for a chat loop.
const NOT_TEXT: &[&str] = &[
    // pictures and video out
    "image",
    "imagen",
    "dalle",
    "flux",
    "sdxl",
    "diffusion",
    "midjourney",
    "video",
    "sora",
    "veo",
    // segmentation
    "sam",
    // vectors, not words
    "embed",
    "embedding",
    "embeddings",
    "rerank",
    "reranker",
    // speech and audio in or out
    "whisper",
    "tts",
    "transcribe",
    "transcription",
    "speech",
    "voice",
    "audio",
    "realtime",
    // classifiers
    "moderation",
];

pub fn is_text_model(id: &str) -> bool {
    let id = id.to_lowercase();
    // `dall-e` splits into two harmless words, so it is checked whole.
    !id.contains("dall-e")
        && !id
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| NOT_TEXT.contains(&word))
}

/// `(offered, hidden)`, each in the order given.
pub fn split(ids: Vec<String>) -> (Vec<String>, Vec<String>) {
    ids.into_iter().partition(|id| is_text_model(id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metas_non_text_models_are_hidden_and_its_text_models_are_not() {
        // The ids are the ones Meta's model page lists.
        for hidden in ["muse-image-1.0", "muse-voice-transcribe-1.0", "sam-3.1"] {
            assert!(!is_text_model(hidden), "{hidden}");
        }
        for shown in [
            "muse-spark-1.3",
            "muse-spark-1.3-contributor",
            "muse-ember-1.1",
            "muse-wonder-1.0",
        ] {
            assert!(is_text_model(shown), "{shown}");
        }
    }

    #[test]
    fn other_providers_media_models_are_hidden_too() {
        for hidden in [
            "dall-e-3",
            "text-embedding-3-small",
            "whisper-1",
            "tts-1-hd",
            "gpt-image-1",
            "gpt-4o-realtime-preview",
            "black-forest-labs/flux-1.1-pro",
            "omni-moderation-latest",
        ] {
            assert!(!is_text_model(hidden), "{hidden}");
        }
        for shown in ["gpt-4o", "deepseek-chat", "llama3.1:8b", "qwen/qwen3-coder"] {
            assert!(is_text_model(shown), "{shown}");
        }
    }

    #[test]
    fn a_word_only_matches_whole_not_inside_another_word() {
        // `sam` is a segmentation model, `samba` and `sampler` are not.
        assert!(is_text_model("samba-coder"));
        assert!(is_text_model("imagine-8b"));
        assert!(!is_text_model("vendor/sam-3.1"));
    }

    #[test]
    fn splitting_keeps_order_and_loses_nothing() {
        let ids: Vec<String> = ["b-chat", "sam-3.1", "a-chat", "muse-image-1.0"]
            .map(String::from)
            .into();
        let (shown, hidden) = split(ids);
        assert_eq!(shown, ["b-chat", "a-chat"]);
        assert_eq!(hidden, ["sam-3.1", "muse-image-1.0"]);
    }
}
