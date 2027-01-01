//! `/connect` and `/model` inside the TUI.
//!
//! The chat has the same two commands (`connect.rs`) as one straight-line
//! `async fn` that reads lines as it goes. A full-screen UI cannot block like
//! that: it must keep drawing and reading keys while a request is out. So the
//! same steps become a small state machine, [`Flow`], and each network call
//! runs on the runtime while the screen shows "working".
//!
//! Same rules as the chat, because they are the point:
//! - **a key never becomes an event.** It is typed into the `Key` step of an
//!   overlay that is handled before any screen sees the key, so it cannot land
//!   in a draft, and a draft is the only thing that is ever sent to the agent.
//!   It is shown as dots.
//! - **nothing is saved until the model passed `qualify`** (or you chose to
//!   use it anyway), so a wrong key or an unfit model leaves no trace.
//! - a key from the environment is used but never copied into the key file.
//!
//! What is saved is what the *next* worker reads at start (`startup()` in
//! main.rs). A session already running keeps the provider it began with.
//!
//! NAIVE: the provider list is the built-in catalog, the model filter is a
//! plain substring match, and a model is tested before it is chosen, never
//! after. A background refresh of models, and remembering the last filter, are
//! not here.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use forge::providers::catalog::{ProviderInfo, find};
use forge::providers::released::Offer;
use forge::providers::credentials::{Resolved, clean_key, resolve_key};
use forge::providers::pricing::PriceBook;
use forge::providers::provider::ProviderError;
use forge::providers::qualify::{Status, Verdict};
use forge::providers::selection::Selection;
use forge::providers::vault::Vault;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use tokio::runtime::Handle;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use super::status::{Level, Note};
use crate::connect::{Backend, Live};

/// Reads an environment variable; a parameter so tests need not touch the real one.
pub type Env = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

type Fut<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// The two things that need a network. A trait object, so tests can answer
/// without one. (`connect::Backend` is the same pair as an `async fn` trait,
/// which cannot be a trait object; this boxes the futures.)
pub trait Net: Send + Sync {
    fn models(
        &self,
        provider: &'static ProviderInfo,
        endpoint: String,
        key: Option<String>,
    ) -> Fut<Result<Vec<String>, ProviderError>>;

    fn verdict(
        &self,
        provider: &'static ProviderInfo,
        endpoint: String,
        key: Option<String>,
        model: String,
    ) -> Fut<Verdict>;
}

pub struct LiveNet;

impl Net for LiveNet {
    fn models(
        &self,
        provider: &'static ProviderInfo,
        endpoint: String,
        key: Option<String>,
    ) -> Fut<Result<Vec<String>, ProviderError>> {
        Box::pin(async move { Live.models(provider, &endpoint, key.as_deref()).await })
    }

    fn verdict(
        &self,
        provider: &'static ProviderInfo,
        endpoint: String,
        key: Option<String>,
        model: String,
    ) -> Fut<Verdict> {
        Box::pin(async move {
            Live.verdict(provider, &endpoint, key.as_deref(), &model)
                .await
        })
    }
}

/// What the flows need from the outside world.
pub struct Accounts {
    /// `~/.forge-agent`.
    pub dir: PathBuf,
    pub env: Env,
    pub net: Arc<dyn Net>,
    pub runtime: Handle,
}

/// The key to use and whether it is ours to store. An environment key is
/// used but never written to the key file.
pub struct Auth {
    key: Option<String>,
    store: bool,
}

pub enum Job {
    Listing,
    Testing(String),
}

pub enum Done {
    Models(Result<Vec<String>, ProviderError>),
    Verdict(Verdict),
}

/// No `Debug`: a `Flow` can hold a key.
pub enum Flow {
    Providers {
        offered: Vec<&'static ProviderInfo>,
        sel: usize,
    },
    Key {
        provider: &'static ProviderInfo,
        typed: String,
        notice: Option<String>,
    },
    Working {
        provider: &'static ProviderInfo,
        auth: Auth,
        job: Job,
        rx: oneshot::Receiver<Done>,
        task: JoinHandle<()>,
    },
    Models {
        provider: &'static ProviderInfo,
        auth: Auth,
        /// Models proven on this machine come first.
        pool: Vec<String>,
        verified: Vec<String>,
        listed: bool,
        filter: String,
        sel: usize,
        notice: Option<String>,
        /// For the price beside each model; read once, not per frame.
        prices: Option<PriceBook>,
    },
    Unfit {
        provider: &'static ProviderInfo,
        auth: Auth,
        model: String,
        lines: Vec<String>,
    },
    /// How hard the model should think. Comes after a model is picked, when the
    /// model list knows levels for it, and by itself with `/thinking`.
    Thinking {
        provider: &'static ProviderInfo,
        model: String,
        levels: Vec<String>,
        /// 0 is "the model decides", then the levels.
        sel: usize,
        /// What was just saved, if a model was picked before this.
        saved: Option<String>,
    },
}

/// What a key or a poll did to the flow.
pub enum Next {
    Open(Flow),
    /// Closed, with something to tell the person (also when cancelled).
    Close(Option<Note>),
}

impl Accounts {
    pub fn connect(&self) -> Flow {
        Flow::Providers { offered: self.offer().providers(), sel: 0 }
    }

    fn offer(&self) -> Offer {
        Offer::from_env(&*self.env)
    }

    /// `/model`: the models of the provider already in use, with its key.
    pub fn model(&self) -> Result<Flow, String> {
        let selected = Selection::in_dir(&self.dir)
            .selected()
            .map_err(|e| e.to_string())?
            .ok_or("no provider connected yet: /connect first")?;
        let provider = find(&selected.provider)
            .ok_or("the selected provider is not one this forge knows: /connect again")?;
        let auth = match resolve_key(provider, &*self.env, &Vault::open(&self.dir, &*self.env))
            .map_err(|e| e.to_string())?
        {
            Resolved::Key(key, _) => Auth {
                key: Some(key.expose().to_owned()),
                store: false,
            },
            Resolved::NoKeyNeeded => Auth {
                key: None,
                store: false,
            },
            Resolved::Missing => return Err("that provider has no key: /connect it again".into()),
        };
        Ok(self.list(provider, auth))
    }

    /// `/thinking`: the levels of the model in use.
    pub fn thinking(&self) -> Result<Flow, String> {
        let selected = Selection::in_dir(&self.dir)
            .selected()
            .map_err(|e| e.to_string())?
            .ok_or("no provider connected yet: /connect first")?;
        let provider = find(&selected.provider)
            .ok_or("the selected provider is not one this forge knows: /connect again")?;
        self.levels_of(provider, &selected.model, None).ok_or_else(|| {
            format!("the model list (models.dev) gives no thinking levels for {}", selected.model)
        })
    }

    /// The page of the model's levels, with the one in use picked. `None` when
    /// none are known: a guessed word would make the provider refuse every
    /// request.
    fn levels_of(&self, provider: &'static ProviderInfo, model: &str, saved: Option<String>) -> Option<Flow> {
        let levels = PriceBook::load(&self.dir)?.efforts(provider.id, model).to_vec();
        if levels.is_empty() {
            return None;
        }
        let now = Selection::in_dir(&self.dir).thinking(provider.id, model);
        let sel = now.and_then(|now| levels.iter().position(|l| *l == now)).map_or(0, |i| i + 1);
        Some(Flow::Thinking { provider, model: model.to_owned(), levels, sel, saved })
    }

    /// Keep the model, then ask how hard it should think if that can be chosen.
    fn save_then_ask(&self, provider: &'static ProviderInfo, auth: &Auth, model: &str, fits: bool) -> Next {
        let note = self.save(provider, auth, model, fits);
        if note.level == Level::Good
            && let Some(flow) = self.levels_of(provider, model, Some(note.text.clone()))
        {
            return Next::Open(flow);
        }
        Next::Close(Some(note))
    }

    fn list(&self, provider: &'static ProviderInfo, auth: Auth) -> Flow {
        let endpoint = provider.endpoint(&*self.env);
        let (tx, rx) = oneshot::channel();
        let net = self.net.clone();
        let key = auth.key.clone();
        let task = self.runtime.spawn(async move {
            let _ = tx.send(Done::Models(net.models(provider, endpoint, key).await));
        });
        Flow::Working {
            provider,
            auth,
            job: Job::Listing,
            rx,
            task,
        }
    }

    fn test(&self, provider: &'static ProviderInfo, auth: Auth, model: String) -> Flow {
        let endpoint = provider.endpoint(&*self.env);
        let (tx, rx) = oneshot::channel();
        let net = self.net.clone();
        let (key, tested) = (auth.key.clone(), model.clone());
        let task = self.runtime.spawn(async move {
            let _ = tx.send(Done::Verdict(
                net.verdict(provider, endpoint, key, tested).await,
            ));
        });
        Flow::Working {
            provider,
            auth,
            job: Job::Testing(model),
            rx,
            task,
        }
    }

    /// Where a provider's flow goes after it is picked: ask for a key, or, for
    /// a server that needs none, straight to its models.
    fn picked(&self, provider: &'static ProviderInfo) -> Flow {
        if provider.key_env.is_some() {
            Flow::Key {
                provider,
                typed: String::new(),
                notice: None,
            }
        } else {
            self.list(
                provider,
                Auth {
                    key: None,
                    store: false,
                },
            )
        }
    }

    pub fn on_key(&self, flow: Flow, key: KeyEvent) -> Next {
        // Ctrl-C closes whatever is open (the App quits on it elsewhere only
        // when no overlay is up).
        let ctrl_c =
            key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c');
        if let Flow::Working { task, .. } = &flow {
            if ctrl_c || key.code == KeyCode::Esc {
                // Dropping the request cancels it.
                task.abort();
                return Next::Close(Some(Note::new("cancelled; nothing was saved", Level::Info)));
            }
            // Any other key waits for the answer.
            return Next::Open(flow);
        }
        match flow {
            _ if ctrl_c => {
                Next::Close(Some(Note::new("cancelled; nothing was saved", Level::Info)))
            }
            Flow::Working { .. } => unreachable!("handled above"),
            Flow::Providers { offered, sel } => {
                let count = offered.len();
                let sel = match key.code {
                    KeyCode::Up => (sel + count - 1) % count,
                    KeyCode::Down => (sel + 1) % count,
                    KeyCode::Enter => return Next::Open(self.picked(offered[sel])),
                    KeyCode::Esc => return Next::Close(None),
                    _ => sel,
                };
                Next::Open(Flow::Providers { offered, sel })
            }
            Flow::Key {
                provider,
                mut typed,
                notice,
            } => match key.code {
                KeyCode::Esc => {
                    Next::Close(Some(Note::new("cancelled; nothing was saved", Level::Info)))
                }
                KeyCode::Backspace => {
                    typed.pop();
                    Next::Open(Flow::Key {
                        provider,
                        typed,
                        notice: None,
                    })
                }
                KeyCode::Char(c) if !c.is_control() => {
                    typed.push(c);
                    Next::Open(Flow::Key {
                        provider,
                        typed,
                        notice: None,
                    })
                }
                KeyCode::Enter if typed.trim().is_empty() => Next::Open(Flow::Key {
                    provider,
                    typed,
                    notice,
                }),
                KeyCode::Enter => match clean_key(&typed) {
                    Ok(cleaned) => Next::Open(self.list(
                        provider,
                        Auth {
                            key: Some(cleaned),
                            store: true,
                        },
                    )),
                    Err(why) => Next::Open(Flow::Key {
                        provider,
                        typed: String::new(),
                        notice: Some(format!("{why}. Nothing was saved.")),
                    }),
                },
                _ => Next::Open(Flow::Key {
                    provider,
                    typed,
                    notice,
                }),
            },
            Flow::Models {
                provider,
                auth,
                pool,
                verified,
                listed,
                mut filter,
                mut sel,
                notice,
                prices,
            } => {
                let hits = narrow(&pool, &filter).len();
                match key.code {
                    KeyCode::Esc => {
                        return Next::Close(Some(Note::new(
                            "cancelled; nothing was saved",
                            Level::Info,
                        )));
                    }
                    KeyCode::Up if hits > 0 => sel = (sel + hits - 1) % hits,
                    KeyCode::Down if hits > 0 => sel = (sel + 1) % hits,
                    KeyCode::Backspace => {
                        filter.pop();
                        sel = 0;
                    }
                    KeyCode::Char(c) if !c.is_control() => {
                        filter.push(c);
                        sel = 0;
                    }
                    KeyCode::Enter => {
                        let shown = narrow(&pool, &filter);
                        let word = filter.trim();
                        // A listed model, else (no list, or no match) what
                        // was typed, if it is one word: the id.
                        // Typing an id past the list is for testing models.
                        let any = self.offer() == Offer::Everything;
                        let model = shown.get(sel).map(|m| (*m).clone()).or_else(|| {
                            (any && !word.is_empty() && !word.contains(' ')).then(|| word.to_owned())
                        });
                        if let Some(model) = model {
                            return Next::Open(self.test(provider, auth, model));
                        }
                    }
                    _ => {}
                }
                Next::Open(Flow::Models {
                    provider,
                    auth,
                    pool,
                    verified,
                    listed,
                    filter,
                    sel,
                    notice,
                    prices,
                })
            }
            Flow::Unfit {
                provider,
                auth,
                model,
                lines,
            } => match key.code {
                // Deliberate: a letter, not Enter, so a stray Enter cannot
                // keep a model that failed its test.
                KeyCode::Char('u') => self.save_then_ask(provider, &auth, &model, false),
                KeyCode::Esc => Next::Close(Some(Note::new("nothing was saved", Level::Info))),
                _ => Next::Open(Flow::Unfit {
                    provider,
                    auth,
                    model,
                    lines,
                }),
            },
            Flow::Thinking { provider, model, levels, mut sel, saved } => {
                let count = levels.len() + 1;
                match key.code {
                    // The model is already kept; only the level stays as it was.
                    KeyCode::Esc => return Next::Close(saved.map(|text| Note::new(text, Level::Good))),
                    KeyCode::Up => sel = (sel + count - 1) % count,
                    KeyCode::Down => sel = (sel + 1) % count,
                    KeyCode::Enter => {
                        let level = sel.checked_sub(1).map(|i| levels[i].as_str());
                        let done = Selection::in_dir(&self.dir).set_thinking(provider.id, &model, level);
                        return Next::Close(Some(match done {
                            Ok(()) => Note::new(
                                format!(
                                    "{model}: thinking is {}, from the next message on",
                                    level.unwrap_or("left to the model")
                                ),
                                Level::Good,
                            ),
                            Err(why) => Note::new(format!("could not save: {why}"), Level::Bad),
                        }));
                    }
                    _ => {}
                }
                Next::Open(Flow::Thinking { provider, model, levels, sel, saved })
            }
        }
    }

    /// Called every tick: did the network answer?
    pub fn poll(&self, flow: Flow) -> Next {
        let Flow::Working {
            provider,
            auth,
            job,
            mut rx,
            task,
        } = flow
        else {
            return Next::Open(flow);
        };
        let done = match rx.try_recv() {
            Ok(done) => done,
            Err(oneshot::error::TryRecvError::Empty) => {
                return Next::Open(Flow::Working {
                    provider,
                    auth,
                    job,
                    rx,
                    task,
                });
            }
            Err(oneshot::error::TryRecvError::Closed) => {
                return Next::Close(Some(Note::new(
                    "the request ended without an answer",
                    Level::Bad,
                )));
            }
        };
        match (job, done) {
            (Job::Listing, Done::Models(Err(ProviderError::Auth(_)))) => {
                if auth.store {
                    Next::Open(Flow::Key {
                        provider,
                        typed: String::new(),
                        notice: Some("the provider rejected that key. Nothing was saved.".into()),
                    })
                } else {
                    Next::Close(Some(Note::new(
                        "the provider rejected the key in use",
                        Level::Bad,
                    )))
                }
            }
            (Job::Listing, Done::Models(result)) => {
                let offer = self.offer();
                let (all, listed, notice, returned) = match result {
                    Ok(models) if offer == Offer::Tested => {
                        let returned = models.clone();
                        let ours = offer.models(provider.id, Some(models));
                        // Say so, or a person looks for the model they know.
                        let note = match ours.len() {
                            0 => "this provider no longer offers any model that forge was tested with".to_owned(),
                            _ => "only models that forge was tested with are listed".to_owned(),
                        };
                        (ours, true, Some(note), returned)
                    }
                    Err(why) if offer == Offer::Tested => (
                        offer.models(provider.id, None),
                        true,
                        Some(format!("could not ask the provider for its models ({why:?}); these should work")),
                        offer.models(provider.id, None),
                    ),
                    Ok(models) => {
                        // What the provider returned, before the kind filter
                        // below hides anything: "gone" must mean absent from
                        // the provider's answer, not merely not offered.
                        let returned = models.clone();
                        // Image, speech and embedding models cannot run the
                        // agent. Not offered; an exact id typed is still used.
                        let (shown, hidden) = forge::providers::kinds::split(models);
                        let note = (!hidden.is_empty()).then(|| {
                            format!(
                                "{} image, speech or embedding models hidden; type an exact id to use one",
                                hidden.len()
                            )
                        });
                        (shown, true, note, returned)
                    }
                    // A server with no model list still works: type the id.
                    Err(why) => (
                        Vec::new(),
                        false,
                        Some(format!(
                            "could not list models ({why:?}); type the model id"
                        )),
                        Vec::new(),
                    ),
                };
                let selection = Selection::in_dir(&self.dir);
                let mut verified = selection.verified(provider.id).unwrap_or_default();
                let prices = PriceBook::load(&self.dir);
                // Only a list we actually got can say a model is missing; a
                // failed fetch must not wipe what was proven.
                let mut notice = notice;
                if listed {
                    let gone = vanished(&verified, &returned);
                    if !gone.is_empty() {
                        // Not offered, and forgotten: it would fail anyway.
                        // Said once here, since the row is about to disappear.
                        let _ = selection.unverify(provider.id, &gone);
                        verified.retain(|m| !gone.contains(m));
                        notice = Some(format!(
                            "no longer offered by the provider, removed: {}",
                            gone.join(", ")
                        ));
                    }
                }
                if offer == Offer::Tested {
                    verified.retain(|m| all.contains(m));
                }
                let pool = arrange(&verified, all, |m| {
                    prices
                        .as_ref()
                        .is_some_and(|b| b.is_deprecated(provider.id, m))
                });
                let sel = provider
                    .default_model
                    .and_then(|d| pool.iter().position(|m| m == d))
                    .unwrap_or(0);
                Next::Open(Flow::Models {
                    provider,
                    auth,
                    pool,
                    verified,
                    listed,
                    filter: String::new(),
                    sel,
                    notice,
                    prices,
                })
            }
            (Job::Testing(model), Done::Verdict(verdict)) => {
                if verdict.fits() {
                    self.save_then_ask(provider, &auth, &model, true)
                } else {
                    let lines = verdict
                        .checks
                        .iter()
                        .map(|c| match (&c.status, c.required) {
                            (Status::Pass, _) => format!("ok    {}", c.name),
                            (Status::Fail(why), true) => format!("FAIL  {}: {why}", c.name),
                            (Status::Fail(why), false) => format!("warn  {}: {why}", c.name),
                            (Status::Skipped, _) => format!("--    {} (not tried)", c.name),
                        })
                        .collect();
                    Next::Open(Flow::Unfit {
                        provider,
                        auth,
                        model,
                        lines,
                    })
                }
            }
            _ => Next::Close(Some(Note::new(
                "the answer did not match the question",
                Level::Bad,
            ))),
        }
    }

    /// Only now, with the key accepted and the model usable (or chosen anyway),
    /// is anything kept.
    fn save(&self, provider: &ProviderInfo, auth: &Auth, model: &str, fits: bool) -> Note {
        let saved = (|| -> Result<(), String> {
            if auth.store
                && let Some(key) = &auth.key
            {
                Vault::open(&self.dir, &*self.env)
                    .set(provider.id, key)
                    .map_err(|e| e.to_string())?;
            }
            let selection = Selection::in_dir(&self.dir);
            if fits {
                selection
                    .record_verified(provider.id, model)
                    .map_err(|e| e.to_string())?;
            }
            selection
                .select(provider.id, model)
                .map_err(|e| e.to_string())
        })();
        match saved {
            Ok(()) => Note::new(
                format!(
                    "connected {} with {model}: the next task uses it; a session already running keeps its own",
                    provider.name
                ),
                Level::Good,
            ),
            Err(why) => Note::new(format!("could not save: {why}"), Level::Bad),
        }
    }
}

/// `  $0.1 in / $0.2 out per 1M`, or nothing when the list has no price (which
/// is not the same as free).
fn price_text(book: Option<&PriceBook>, provider: &str, model: &str) -> String {
    let Some(price) = book.and_then(|b| b.get(provider, model)) else {
        return String::new();
    };
    if price == forge::providers::pricing::Price::FREE {
        return "  free (local)".into();
    }
    format!(
        "  ${} in / ${} out per 1M",
        trim(price.input),
        trim(price.output)
    )
}

fn trim(n: f64) -> String {
    let s = format!("{n:.3}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// Models proven on this machine that the provider's list no longer returns.
/// The second deprecation signal: models.dev can lag or never list a model
/// (docs/notes/pricing.md), the provider's own answer cannot.
fn vanished(verified: &[String], returned: &[String]) -> Vec<String> {
    verified
        .iter()
        .filter(|m| !returned.contains(m))
        .cloned()
        .collect()
}

/// The picker's order: models proven here first (the order they were proven),
/// then the rest A to Z ignoring case, with models.dev's deprecated ones last.
/// The provider's own order is arbitrary (often by creation date), which
/// made a long list impossible to scan.
fn arrange(
    verified: &[String],
    mut rest: Vec<String>,
    deprecated: impl Fn(&str) -> bool,
) -> Vec<String> {
    rest.retain(|m| !verified.contains(m));
    rest.sort_by_key(|m| (deprecated(m), m.to_lowercase()));
    verified.iter().cloned().chain(rest).collect()
}

/// The pool narrowed by a typed fragment, in order.
fn narrow<'a>(pool: &'a [String], filter: &str) -> Vec<&'a String> {
    let needle = filter.trim().to_lowercase();
    pool.iter()
        .filter(|m| needle.is_empty() || m.to_lowercase().contains(&needle))
        .collect()
}

const AMBER: Color = Color::Rgb(0xf0, 0xa0, 0x4b);
const DIM: Color = Color::Rgb(0x9a, 0x8e, 0x80);
const GREEN: Color = Color::Rgb(0x8f, 0xbf, 0x7f);
const RED: Color = Color::Rgb(0xe0, 0x6c, 0x5a);
const ROWS: usize = 14;

/// In the list on the screen, if there is one: which row is picked, counted from
/// the first shown, and how many are shown.
pub fn picking(flow: &Flow) -> Option<(usize, usize)> {
    match flow {
        Flow::Providers { offered, sel } => Some((*sel, offered.len())),
        Flow::Thinking { levels, sel, .. } => Some((*sel, levels.len() + 1)),
        Flow::Models { pool, filter, sel, .. } => {
            let start = sel.saturating_sub(ROWS - 1);
            let count = narrow(pool, filter).len().saturating_sub(start).min(ROWS);
            (count > 0).then_some((sel - start, count))
        }
        _ => None,
    }
}

/// Title, lines, and the line to keep on screen.
pub fn view(flow: &Flow, accounts: &Accounts) -> (String, Vec<Line<'static>>, Option<usize>) {
    let dim = Style::new().fg(DIM);
    let highlight = |on: bool| {
        if on {
            Style::new().add_modifier(Modifier::REVERSED)
        } else {
            Style::new()
        }
    };
    match flow {
        Flow::Providers { offered, sel } => {
            let stored = Vault::open(&accounts.dir, &*accounts.env)
                .providers()
                .unwrap_or_default();
            let lines = offered
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    let mark = if stored.iter().any(|s| s == p.id) {
                        "  key stored"
                    } else if p.key_env.is_none() {
                        "  no key needed"
                    } else {
                        ""
                    };
                    Line::from(vec![
                        Span::styled(format!(" {:<18}", p.name), highlight(i == *sel)),
                        Span::styled(format!(" {:<12}", p.id), dim),
                        Span::styled(mark, Style::new().fg(GREEN)),
                    ])
                })
                .collect();
            (
                " connect · pick a provider · ↑↓ · Enter · Esc ".into(),
                lines,
                Some(*sel),
            )
        }
        Flow::Key {
            provider,
            typed,
            notice,
        } => {
            let mut lines = vec![Line::from(vec![
                Span::raw(format!(" {} ", provider.name)),
                Span::styled(provider.base_url, dim),
            ])];
            if let Some(note) = provider.note {
                lines.push(Line::styled(format!(" {note}"), Style::new().fg(AMBER)));
            }
            if let Some(var) = provider.key_env
                && (accounts.env)(var).is_some_and(|v| !v.trim().is_empty())
            {
                lines.push(Line::styled(
                    format!(" {var} is set and wins over a stored key; what you paste is kept for when it is not"),
                    dim,
                ));
            }
            lines.push(Line::raw(""));
            // Dots, never the key. Capped so a long key does not scroll away.
            let dots = "•".repeat(typed.chars().count().min(60));
            lines.push(Line::from(vec![
                Span::styled(" API key  ", dim),
                Span::styled(dots, Style::new().fg(AMBER)),
                Span::styled("▏", Style::new().fg(AMBER)),
            ]));
            if let Some(notice) = notice {
                lines.push(Line::styled(format!(" {notice}"), Style::new().fg(RED)));
            }
            (
                " connect · paste the key (hidden) · Enter · Esc ".into(),
                lines,
                None,
            )
        }
        Flow::Working { provider, job, .. } => {
            let what = match job {
                Job::Listing => format!("checking the key and listing {}'s models…", provider.name),
                Job::Testing(model) => format!("testing {model} (a tool call and a reply)…"),
            };
            (
                " working · Esc cancels ".into(),
                vec![Line::styled(format!(" {what}"), dim)],
                None,
            )
        }
        Flow::Models {
            provider,
            pool,
            verified,
            filter,
            sel,
            notice,
            listed,
            prices,
            ..
        } => {
            let shown = narrow(pool, filter);
            let mut lines = vec![Line::from(vec![
                Span::styled(" filter  ", dim),
                Span::raw(filter.clone()),
                Span::styled("▏", Style::new().fg(AMBER)),
                Span::styled(
                    if *listed {
                        format!("   {} of {}", shown.len(), pool.len())
                    } else {
                        "   no list: type the model id, Enter".into()
                    },
                    dim,
                ),
            ])];
            if let Some(notice) = notice {
                lines.push(Line::styled(format!(" {notice}"), Style::new().fg(AMBER)));
            }
            // A window around the selection: some providers list hundreds.
            let start = sel.saturating_sub(ROWS - 1);
            let first = lines.len();
            for (i, m) in shown.iter().enumerate().skip(start).take(ROWS) {
                lines.push(Line::from(vec![
                    Span::styled(format!(" {m}"), highlight(i == *sel)),
                    Span::styled(
                        if verified.contains(m) {
                            "  works here"
                        } else {
                            ""
                        },
                        Style::new().fg(GREEN),
                    ),
                    Span::styled(
                        if prices
                            .as_ref()
                            .is_some_and(|b| b.is_deprecated(provider.id, m))
                        {
                            "  deprecated"
                        } else {
                            ""
                        },
                        Style::new().fg(AMBER),
                    ),
                    Span::styled(price_text(prices.as_ref(), provider.id, m), dim),
                ]));
            }
            (
                format!(
                    " {} · pick a model · type to filter · Enter · Esc ",
                    provider.name
                ),
                lines,
                Some(first + sel.saturating_sub(start)).filter(|_| !shown.is_empty()),
            )
        }
        Flow::Thinking { model, levels, sel, .. } => {
            let mut lines = vec![
                Line::raw(format!(" How hard should {model} think?")),
                Line::styled(" More thinking is slower and costs more: it is billed as output.", dim),
                Line::raw(""),
            ];
            let first = lines.len();
            let rows = std::iter::once("default").chain(levels.iter().map(String::as_str));
            lines.extend(rows.enumerate().map(|(i, level)| {
                Line::from(vec![
                    Span::styled(format!(" {level:<12}"), highlight(i == *sel)),
                    Span::styled(if i == 0 { "the model decides" } else { "" }, dim),
                ])
            }));
            (" thinking · ↑↓ pick · Enter use it · Esc go back ".into(), lines, Some(first + sel))
        }
        Flow::Unfit { model, lines, .. } => {
            let mut out = vec![Line::styled(
                format!(" {model} did not pass the quick test"),
                Style::new().fg(RED),
            )];
            out.extend(lines.iter().map(|l| Line::styled(format!(" {l}"), dim)));
            out.push(Line::raw(""));
            out.push(Line::styled(
                " The test is a floor, not proof: a model can miss it and still work.",
                dim,
            ));
            out.push(Line::styled(
                " u use it anyway    Esc keep nothing",
                Style::new().fg(AMBER),
            ));
            (" unfit model ".into(), out, None)
        }
    }
}

#[cfg(test)]
mod vanished_tests {
    use super::{arrange, vanished};

    fn v(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_verified_model_the_provider_stopped_returning_is_gone() {
        let gone = vanished(&v(&["old-1.3", "kept"]), &v(&["kept", "new"]));
        assert_eq!(gone, v(&["old-1.3"]));
    }

    #[test]
    fn nothing_verified_or_everything_still_listed_means_nothing_gone() {
        assert!(vanished(&[], &v(&["a"])).is_empty());
        assert!(vanished(&v(&["a"]), &v(&["a", "b"])).is_empty());
    }

    #[test]
    fn proven_first_then_a_to_z_ignoring_case_with_deprecated_last() {
        let out = arrange(
            &v(&["zeta"]),
            v(&["beta", "Alpha", "zeta", "old-a", "Charlie"]),
            |m| m.starts_with("old"),
        );
        assert_eq!(out, v(&["zeta", "Alpha", "beta", "Charlie", "old-a"]));
    }
}
