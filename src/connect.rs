//! `/connect` and `/logout` in the line chat (ticket #8 keeps this working).
//!
//! The flow itself lives in `forge::chat_shared`, shared with the workspace
//! chat pane. This module re-exports it so existing imports keep working,
//! and keeps the line-chat tests here, running against the shared code.

pub use forge::chat_shared::{Connections, Live};

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use super::*;
    use forge::chat_shared::{Accounts, Backend, Input};
    use forge::providers::catalog::ProviderInfo;
    use forge::providers::provider::ProviderError;
    use forge::providers::qualify::{Check, Status, Verdict};
    use tokio::sync::Notify;

    const KEY: &str = "sk-live-0123456789abcdef";

    /// Lines and secrets are separate queues, so a key that went down the
    /// wrong path is not found by the right one.
    struct Typed {
        lines: VecDeque<String>,
        secrets: VecDeque<String>,
        /// How many times each was asked for.
        asked: (usize, usize),
    }

    impl Typed {
        fn new(lines: &[&str], secrets: &[&str]) -> Self {
            Self {
                lines: lines.iter().map(|s| (*s).to_owned()).collect(),
                secrets: secrets.iter().map(|s| (*s).to_owned()).collect(),
                asked: (0, 0),
            }
        }
    }

    impl Input for Typed {
        async fn next_line(&mut self) -> Option<String> {
            self.asked.0 += 1;
            self.lines.pop_front()
        }
        async fn next_secret(&mut self, prompt: &str) -> Result<Option<String>, String> {
            self.asked.1 += 1;
            assert!(
                prompt.contains("hidden"),
                "the prompt must say input is hidden"
            );
            Ok(self.secrets.pop_front())
        }
    }

    /// A terminal that cannot hide input.
    struct Visible;

    impl Input for Visible {
        async fn next_line(&mut self) -> Option<String> {
            None
        }
        async fn next_secret(&mut self, _: &str) -> Result<Option<String>, String> {
            Err("cannot turn terminal echo off".into())
        }
    }

    struct Fake {
        models: Result<Vec<String>, ProviderError>,
        /// Models that pass; others fail with this reason.
        passes: Vec<&'static str>,
        calls: Mutex<Vec<(String, Option<String>, String)>>,
    }

    impl Fake {
        fn new(models: &[&str], passes: &[&'static str]) -> Self {
            Self {
                models: Ok(models.iter().map(|m| (*m).to_owned()).collect()),
                passes: passes.to_vec(),
                calls: Mutex::default(),
            }
        }
    }

    impl Backend for Fake {
        async fn models(
            &self,
            provider: &ProviderInfo,
            endpoint: &str,
            key: Option<&str>,
        ) -> Result<Vec<String>, ProviderError> {
            self.calls.lock().unwrap().push((
                format!("{}@{endpoint}", provider.id),
                key.map(str::to_owned),
                "models".into(),
            ));
            self.models.clone()
        }
        async fn verdict(
            &self,
            _: &ProviderInfo,
            _: &str,
            _: Option<&str>,
            model: &str,
        ) -> Verdict {
            let pass = self.passes.contains(&model);
            Verdict {
                model: model.into(),
                checks: vec![
                    Check {
                        name: "calls a tool",
                        required: true,
                        status: if pass {
                            Status::Pass
                        } else {
                            Status::Fail("it answered in text".into())
                        },
                    },
                    Check {
                        name: "reports token usage",
                        required: false,
                        status: Status::Fail("no token counts".into()),
                    },
                ],
            }
        }
    }

    type Env = fn(&str) -> Option<String>;

    fn no_env(_: &str) -> Option<String> {
        None
    }

    fn setup(fake: Fake) -> (tempfile::TempDir, Connections<Fake, Env>) {
        let home = tempfile::tempdir().unwrap();
        let connections = Connections::new(home.path().join(".forge-agent"), no_env as Env, fake);
        (home, connections)
    }

    async fn connect(c: &mut Connections<Fake, Env>, args: &str, input: &mut Typed) -> String {
        let mut out = Vec::new();
        c.connect(args, input, &mut out, &Notify::new())
            .await
            .unwrap();
        String::from_utf8(out).unwrap()
    }

    fn stored(c: &Connections<Fake, Env>, id: &str) -> Option<String> {
        c.credentials()
            .get(id)
            .unwrap()
            .map(|s| s.expose().to_owned())
    }

    #[tokio::test]
    async fn a_good_key_and_model_are_saved_and_the_key_is_never_shown() {
        let (_home, mut c) = setup(Fake::new(&["m-small", "m-big"], &["m-big"]));
        // Provider by number, model by number; the key only on the secret path.
        let mut input = Typed::new(&["2", "2"], &[KEY]);
        let out = connect(&mut c, "", &mut input).await;

        assert_eq!(stored(&c, "openai").as_deref(), Some(KEY));
        let chosen = c.selection().selected().unwrap().unwrap();
        assert_eq!(
            (chosen.provider.as_str(), chosen.model.as_str()),
            ("openai", "m-big")
        );
        assert_eq!(c.selection().verified("openai").unwrap(), ["m-big"]);
        assert!(!out.contains(KEY), "the key was printed:\n{out}");
        assert!(out.contains("connected OpenAI with m-big"), "{out}");
        // The key was asked for through next_secret, exactly once.
        assert_eq!(input.asked.1, 1);
        // And the backend got it, which is what the listing and probe need.
        let calls = c.backend.calls.lock().unwrap().clone();
        assert_eq!(calls[0].1.as_deref(), Some(KEY));
    }

    #[tokio::test]
    async fn the_model_that_failed_is_not_saved_and_the_key_is_not_kept() {
        let (_home, mut c) = setup(Fake::new(&["m-bad"], &[]));
        let mut input = Typed::new(&["1"], &[KEY]);
        let out = connect(&mut c, "openai", &mut input).await;
        assert!(
            out.contains("FAIL") && out.contains("answered in text"),
            "{out}"
        );
        assert!(out.contains("warn  reports token usage"), "{out}");
        assert!(out.contains("--force"), "{out}");
        assert_eq!(
            stored(&c, "openai"),
            None,
            "a failed model must leave no key"
        );
        assert_eq!(c.selection().selected().unwrap(), None);
        assert!(!out.contains(KEY));
    }

    #[tokio::test]
    async fn force_keeps_a_model_that_failed_but_does_not_vouch_for_it() {
        let (_home, mut c) = setup(Fake::new(&["m-bad"], &[]));
        let mut input = Typed::new(&["1"], &[KEY]);
        let out = connect(&mut c, "openai --force", &mut input).await;
        assert!(out.contains("anyway"), "{out}");
        assert_eq!(stored(&c, "openai").as_deref(), Some(KEY));
        assert_eq!(c.selection().selected().unwrap().unwrap().model, "m-bad");
        assert!(
            c.selection().verified("openai").unwrap().is_empty(),
            "forced is not proven"
        );
    }

    #[tokio::test]
    async fn a_rejected_key_saves_nothing_and_says_so() {
        let mut fake = Fake::new(&[], &[]);
        fake.models = Err(ProviderError::Auth("401".into()));
        let (_home, mut c) = setup(fake);
        let mut input = Typed::new(&[], &[KEY]);
        let out = connect(&mut c, "openai", &mut input).await;
        assert!(out.contains("rejected that key"), "{out}");
        assert_eq!(stored(&c, "openai"), None);
        assert_eq!(c.selection().selected().unwrap(), None);
        assert_eq!(input.asked.0, 0, "it did not go on to ask for a model");
    }

    #[tokio::test]
    async fn a_key_typed_on_the_command_line_is_refused_and_not_repeated() {
        let (_home, mut c) = setup(Fake::new(&["m"], &["m"]));
        let mut input = Typed::new(&[], &[]);
        let out = connect(&mut c, KEY, &mut input).await;
        assert!(out.contains("not a known provider"), "{out}");
        assert!(!out.contains(KEY) && !out.contains("sk-"), "{out}");
        assert_eq!(c.credentials().providers().unwrap(), Vec::<String>::new());
        assert!(
            c.backend.calls.lock().unwrap().is_empty(),
            "nothing was sent anywhere"
        );
    }

    #[tokio::test]
    async fn a_key_that_cannot_be_hidden_is_not_read() {
        let (_home, mut c) = setup(Fake::new(&["m"], &["m"]));
        let mut out = Vec::new();
        c.connect("openai", &mut Visible, &mut out, &Notify::new())
            .await
            .unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("cannot read a key safely"), "{out}");
        assert!(c.backend.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn blank_or_ended_input_cancels_at_every_step() {
        // (arguments, lines typed, secrets typed)
        let cases: [(&str, &[&str], &[&str]); 6] = [
            ("", &[""], &[]),          // no provider chosen
            ("", &[], &[]),            // input ended at the provider list
            ("openai", &[], &[""]),    // blank key
            ("openai", &[], &["   "]), // blank key, spaces only
            ("openai", &[], &[]),      // input ended at the key
            ("openai", &[""], &[KEY]), // no model chosen, and OpenAI has no default
        ];
        for (args, lines, secrets) in cases {
            let (_home, mut c) = setup(Fake::new(&["m"], &["m"]));
            let mut input = Typed::new(lines, secrets);
            let out = connect(&mut c, args, &mut input).await;
            assert!(
                out.contains("cancelled"),
                "{args:?} {lines:?} {secrets:?}: {out}"
            );
            assert_eq!(c.credentials().providers().unwrap(), Vec::<String>::new());
            assert_eq!(c.selection().selected().unwrap(), None);
        }
    }

    #[tokio::test]
    async fn a_pasted_key_with_spaces_inside_is_refused_without_quoting_it() {
        let (_home, mut c) = setup(Fake::new(&["m"], &["m"]));
        let mut input = Typed::new(&[], &["sk-one two"]);
        let out = connect(&mut c, "openai", &mut input).await;
        assert!(
            out.contains("Nothing was saved") && !out.contains("sk-one"),
            "{out}"
        );
    }

    #[tokio::test]
    async fn when_the_provider_lists_no_models_a_typed_id_is_accepted() {
        let mut fake = Fake::new(&[], &["my-model"]);
        fake.models = Err(ProviderError::Other("404".into()));
        let (_home, mut c) = setup(fake);
        let mut input = Typed::new(&["my-model"], &[KEY]);
        let out = connect(&mut c, "groq", &mut input).await;
        assert!(out.contains("could not list models"), "{out}");
        assert_eq!(c.selection().selected().unwrap().unwrap().model, "my-model");
    }

    #[tokio::test]
    async fn a_long_list_is_narrowed_by_typing_part_of_a_name() {
        let many: Vec<String> = (0..40).map(|i| format!("vendor/model-{i:02}")).collect();
        let refs: Vec<&str> = many.iter().map(String::as_str).collect();
        let (_home, mut c) = setup(Fake::new(&refs, &["vendor/model-37"]));
        // "37" matches only model-37, whose number in the narrowed list is 1.
        // (It is two digits, so it is read as a filter only if out of range:
        // 37 is out of the shown 25, so it filters.)
        let mut input = Typed::new(&["37", "1"], &[KEY]);
        let out = connect(&mut c, "openrouter", &mut input).await;
        assert!(out.contains("15 more"), "{out}");
        assert_eq!(
            c.selection().selected().unwrap().unwrap().model,
            "vendor/model-37",
            "{out}"
        );
    }

    #[tokio::test]
    async fn models_proven_here_come_first_and_are_marked() {
        let (_home, mut c) = setup(Fake::new(&["a", "b", "c"], &["c"]));
        c.selection().record_verified("openai", "c").unwrap();
        let mut input = Typed::new(&["1"], &[KEY]);
        let out = connect(&mut c, "openai", &mut input).await;
        assert!(out.contains("1) c (works here)"), "{out}");
        assert_eq!(c.selection().selected().unwrap().unwrap().model, "c");
    }

    #[tokio::test]
    async fn the_default_model_is_taken_on_enter() {
        let (_home, mut c) = setup(Fake::new(&[], &["muse-spark-1.3-contributor"]));
        let mut input = Typed::new(&[""], &[KEY]);
        let out = connect(&mut c, "meta", &mut input).await;
        // Meta's note about training is shown before any key is asked for.
        assert!(out.contains("train on your prompts"), "{out}");
        assert_eq!(
            c.selection().selected().unwrap().unwrap().model,
            "muse-spark-1.3-contributor"
        );
    }

    #[tokio::test]
    async fn a_local_provider_needs_no_key_and_is_never_asked_for_one() {
        let (_home, mut c) = setup(Fake::new(&["llama"], &["llama"]));
        let mut input = Typed::new(&["1"], &[]);
        connect(&mut c, "ollama", &mut input).await;
        assert_eq!(input.asked.1, 0);
        assert_eq!(
            c.selection().selected().unwrap().unwrap().provider,
            "ollama"
        );
        assert_eq!(c.credentials().providers().unwrap(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn ctrl_c_at_a_prompt_cancels_and_saves_nothing() {
        let (_home, mut c) = setup(Fake::new(&["m"], &["m"]));
        let interrupt = Notify::new();
        interrupt.notify_one();
        let mut input = Typed::new(&["1"], &[KEY]);
        let mut out = Vec::new();
        c.connect("openai", &mut input, &mut out, &interrupt)
            .await
            .unwrap();
        assert!(String::from_utf8(out).unwrap().contains("cancelled"));
        assert_eq!(c.credentials().providers().unwrap(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn the_endpoint_comes_from_the_environment_override_when_set() {
        let home = tempfile::tempdir().unwrap();
        let env: Env = |name| (name == "FORGE_BASE_URL").then(|| "http://localhost:9/v1".into());
        let mut c = Connections::new(home.path().to_path_buf(), env, Fake::new(&["m"], &["m"]));
        let mut input = Typed::new(&["1"], &[KEY]);
        connect(&mut c, "openai", &mut input).await;
        assert_eq!(
            c.backend.calls.lock().unwrap()[0].0,
            "openai@http://localhost:9/v1"
        );
    }

    // --- /logout --------------------------------------------------------------

    async fn logout(c: &mut Connections<Fake, Env>, args: &str) -> String {
        let mut out = Vec::new();
        c.logout(args, &mut out).await.unwrap();
        String::from_utf8(out).unwrap()
    }

    #[tokio::test]
    async fn logout_removes_the_key_and_forgets_the_provider() {
        let (_home, mut c) = setup(Fake::new(&[], &[]));
        c.credentials().set("openai", KEY).unwrap();
        c.credentials().set("groq", "other").unwrap();
        c.selection().record_verified("openai", "m").unwrap();
        c.selection().select("openai", "m").unwrap();

        let out = logout(&mut c, "openai").await;
        assert!(out.contains("removed the stored key for openai"), "{out}");
        assert_eq!(stored(&c, "openai"), None);
        assert_eq!(stored(&c, "groq").as_deref(), Some("other"));
        assert_eq!(c.selection().selected().unwrap(), None);
        assert!(c.selection().verified("openai").unwrap().is_empty());
        assert!(!out.contains(KEY));
    }

    #[tokio::test]
    async fn logout_with_no_name_uses_the_selected_provider_or_asks() {
        let (_home, mut c) = setup(Fake::new(&[], &[]));
        c.credentials().set("openai", "a").unwrap();
        c.credentials().set("groq", "b").unwrap();
        let out = logout(&mut c, "").await;
        assert!(
            out.contains("which one?") && out.contains("groq, openai"),
            "{out}"
        );
        assert!(stored(&c, "openai").is_some(), "nothing was removed");

        c.selection().select("groq", "m").unwrap();
        logout(&mut c, "").await;
        assert_eq!(stored(&c, "groq"), None);
        assert!(stored(&c, "openai").is_some());
    }

    #[tokio::test]
    async fn logout_says_when_the_environment_still_provides_a_key() {
        let home = tempfile::tempdir().unwrap();
        let env: Env = |name| (name == "OPENAI_API_KEY").then(|| "from-env".into());
        let mut c = Connections::new(home.path().to_path_buf(), env, Fake::new(&[], &[]));
        c.credentials().set("openai", KEY).unwrap();
        let out = logout(&mut c, "openai").await;
        assert!(out.contains("OPENAI_API_KEY is still set"), "{out}");
    }

    #[tokio::test]
    async fn logout_does_not_repeat_something_that_is_not_a_provider_id() {
        let (_home, mut c) = setup(Fake::new(&[], &[]));
        // This key is lowercase, digits and dashes, so it has the *shape* of an
        // id. It must still not be echoed.
        let out = logout(&mut c, KEY).await;
        assert!(out.contains("no stored key for that provider"), "{out}");
        assert!(!out.contains("sk-"), "{out}");
        // One that cannot be an id at all.
        let out = logout(&mut c, "SK-Live_ABC").await;
        assert!(
            out.contains("not a provider id") && !out.contains("SK-"),
            "{out}"
        );
        assert_eq!(logout(&mut c, "").await.trim(), "no stored keys.");
        assert!(
            logout(&mut c, "groq")
                .await
                .contains("no stored key for groq")
        );
    }
}
