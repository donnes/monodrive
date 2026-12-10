//! Activity: copies, moves, moving to and emptying the Trash in the title bar. A ring of
//! how far they've got, shown while one is queued, running, waiting for an
//! answer or failed, and a popover under it listing those (⌥⌘J), which also shows while
//! the pointer rests on the ring. Agents' jobs show too. A job with several
//! items names the one it's on, and Show Items lists them all. A job
//! waiting at a name that's taken is answered here, which continues the same
//! job. The window asks the owner about once a second, only while a job is
//! going or the popover is open.

use crate::downloads::{self, State as DownloadState};
use crate::format::{format_bytes, grouped, short_reason};
use crate::menu;
use crate::theme::{
    self, ButtonLook, accent, circle_button, content, danger, icon, progress_fill, progress_track,
    row_icon_button, text_button,
};
use crate::{Operations, lock};
use gpui::{
    AnyElement, App, Context, ElementId, EventEmitter, Hsla, KeyBinding, Role, ScrollStrategy,
    Subscription, Task, UniformListScrollHandle, actions, div, prelude::*, px, uniform_list,
};
use monodrive_core::Origin;
use monodrive_core::cloud;
use monodrive_core::ops::{self, Conflict, Done, Job, JobKind, Request, State, Transfer};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

actions!(jobs, [Dismiss]);

pub fn bind(cx: &mut App) {
    crate::keys::bind(cx, [KeyBinding::new("escape", Dismiss, Some("Jobs"))]);
}

/// How often the owner is asked while a job is going or the popover is open.
pub const CHECK: Duration = Duration::from_secs(1);
/// How long a finished job stays in the list.
pub const LINGER: Duration = Duration::from_secs(3);
const WIDTH: f32 = 320.;
/// How many of a job's items its list shows before it scrolls.
const ITEMS_SHOWN: usize = 6;

pub enum JobsEvent {
    /// One of the window's own copies or moves finished, or its own
    /// extraction, compression or emptying of the Trash was cancelled.
    Finished(Job),
    /// One of the window's own jobs stopped at a name that's taken, or failed.
    NeedsYou,
}

#[derive(Default)]
pub struct Jobs {
    /// The owner's jobs, newest first, as it last said. Shared with the
    /// rows drawing them, since an Empty Trash can hold thousands of items.
    jobs: Vec<Rc<Job>>,
    /// The jobs whose items are listed, by id.
    listed: HashMap<u64, Listed>,
    error: Option<String>,
    /// When the window opened, in seconds since 1970. A failed or finished
    /// job shows only if its latest run started since, so last week's
    /// failures don't.
    since: u64,
    /// Runs, by id, that failed and were dismissed.
    dismissed: HashSet<u64>,
    /// Finished runs on their way out of the list, each with its timer.
    leaving: HashMap<u64, Task<()>>,
    /// Finished runs that have left it.
    gone: HashSet<u64>,
    /// The window's own copies and moves, followed until they end.
    followed: HashSet<u64>,
    open: bool,
    /// Hears the owner's journal change, which may be an agent's new job.
    _heard: Option<Task<()>>,
    /// The owner is asked again each `CHECK`.
    watching: bool,
    /// The journal changed while the owner was being asked, so its answer
    /// may be older than the change.
    poked: bool,
    watch: Option<Task<()>>,
    /// Repaints a Download button as its download starts and ends.
    _downloads: Option<Subscription>,
}

/// A job's list of items, while it shows.
struct Listed {
    scroll: UniformListScrollHandle,
    /// Keeps the item in progress in view, until a person scrolls the list.
    follows: bool,
}

impl EventEmitter<JobsEvent> for Jobs {}

impl Jobs {
    pub fn new() -> Self {
        let since = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        Self {
            since,
            ..Self::default()
        }
    }

    /// Checks the jobs each time `changes` says the owner's journal changed.
    pub fn hear(&mut self, changes: async_channel::Receiver<()>, cx: &mut Context<Self>) {
        self._heard = Some(cx.spawn(async move |this, cx| {
            while changes.recv().await.is_ok() {
                if this.update(cx, |this, cx| this.poke(cx)).is_err() {
                    return;
                }
            }
        }));
    }

    /// Follows a job the window started, and asks about it now.
    pub fn follow(&mut self, job: u64, cx: &mut Context<Self>) {
        self.followed.insert(job);
        self.watch(cx);
    }

    pub fn set_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.open = open;
        if open {
            self.watch(cx);
        }
    }

    /// Something changed the owner's journal, maybe an agent's new job.
    fn poke(&mut self, cx: &mut Context<Self>) {
        if self.watching {
            self.poked = true;
        } else {
            self.watch(cx);
        }
    }

    /// Asks the owner now, then each `CHECK` while a job is going or the
    /// popover is open. The owner is taken afresh each time, so a gone one
    /// ends it.
    fn watch(&mut self, cx: &mut Context<Self>) {
        self.watching = true;
        self.watch = Some(cx.spawn(async move |this, cx| {
            loop {
                let ops = cx.update(|cx| cx.try_global::<Operations>().map(|ops| ops.0.clone()));
                let Some(ops) = ops else {
                    let _ = this.update(cx, |this, _| this.watching = false);
                    return;
                };
                let jobs = cx
                    .background_executor()
                    .spawn(async move { lock(&ops).jobs() })
                    .await;
                let more = this.update(cx, |this, cx| {
                    this.take(jobs, cx);
                    this.watching = std::mem::take(&mut this.poked)
                        || this.open
                        || this.jobs.iter().any(|job| job.state.active());
                    this.watching
                });
                if !matches!(more, Ok(true)) {
                    return;
                }
                cx.background_executor().timer(CHECK).await;
            }
        }));
    }

    /// Takes what the owner said, and repaints only if it changed.
    pub fn take(&mut self, jobs: Result<Vec<Job>, String>, cx: &mut Context<Self>) {
        let (jobs, error) = match jobs {
            Ok(jobs) => (jobs, None),
            Err(e) => (Vec::new(), Some(e)),
        };
        for job in &jobs {
            let id = job.id;
            if job.state.active() {
                continue;
            }
            if self.followed.remove(&id) {
                match job.state {
                    State::Completed => cx.emit(JobsEvent::Finished(job.clone())),
                    // Cancelling an extraction, compression or Move to Trash
                    // says what it kept, and Undo can take that back.
                    // Cancelling an Empty Trash says how much it had erased,
                    // and a Remove Worktree that it stayed.
                    State::Cancelled
                        if matches!(
                            job.kind,
                            JobKind::Extract
                                | JobKind::Compress
                                | JobKind::Trash
                                | JobKind::Erase
                                | JobKind::Worktree
                        ) =>
                    {
                        cx.emit(JobsEvent::Finished(job.clone()))
                    }
                    State::Waiting | State::Failed | State::Interrupted => {
                        cx.emit(JobsEvent::NeedsYou)
                    }
                    _ => {}
                }
            }
            let run = job.run;
            let finished = matches!(job.state, State::Completed | State::Cancelled);
            if finished
                && self.new_run(job)
                && !self.gone.contains(&run)
                && !self.leaving.contains_key(&run)
            {
                let leave = cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(LINGER).await;
                    let _ = this.update(cx, |this, cx| {
                        this.leaving.remove(&run);
                        this.gone.insert(run);
                        cx.notify();
                    });
                });
                self.leaving.insert(run, leave);
            }
        }
        if error != self.error || !self.jobs.iter().map(|job| &**job).eq(&jobs) {
            self.jobs = jobs.into_iter().map(Rc::new).collect();
            self.error = error;
            let jobs = &self.jobs;
            self.listed
                .retain(|id, _| jobs.iter().any(|job| job.id == *id));
            self.follow_items();
            cx.notify();
        }
    }

    /// Show Items and Hide Items: a job's items, under it.
    fn toggle_items(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.listed.remove(&id).is_none() {
            let listed = Listed {
                scroll: UniformListScrollHandle::new(),
                follows: true,
            };
            self.listed.insert(id, listed);
            self.follow_items();
        }
        cx.notify();
    }

    /// Scrolls each list that follows its job to the item in progress.
    fn follow_items(&self) {
        for job in &self.jobs {
            let Some(listed) = self.listed.get(&job.id).filter(|listed| listed.follows) else {
                continue;
            };
            // Whole rows, with the last two it finished above it.
            if let Some(ix) = current(job) {
                listed
                    .scroll
                    .scroll_to_item(ix.saturating_sub(2), ScrollStrategy::Top);
            }
        }
    }

    /// Whether the title bar shows the ring.
    pub fn has_ring(&self) -> bool {
        self.shown().next().is_some()
    }

    /// Whether the job's latest run started while the window was open,
    /// whether or not a check saw it going.
    fn new_run(&self, job: &Job) -> bool {
        job.started >= self.since
    }

    /// The jobs the ring and the popover show, newest first.
    fn shown(&self) -> impl Iterator<Item = &Rc<Job>> {
        self.jobs.iter().filter(|job| {
            let run = job.run;
            match job.state {
                State::Queued | State::Running | State::Waiting => true,
                State::Failed | State::Interrupted => {
                    self.new_run(job) && !self.dismissed.contains(&run)
                }
                State::Completed | State::Cancelled => self.leaving.contains_key(&run),
            }
        })
    }

    /// The title bar's ring: how far the jobs shown have got, with a dot
    /// when one waits for an answer or failed. `None` with nothing to show.
    pub fn ring(&self) -> Option<gpui::Stateful<gpui::Div>> {
        let shown: Vec<&Job> = self.shown().map(|job| &**job).collect();
        if shown.is_empty() {
            return None;
        }
        let failed = shown
            .iter()
            .any(|job| matches!(job.state, State::Failed | State::Interrupted));
        let waiting = shown.iter().any(|job| job.state == State::Waiting);
        let badge = (failed || waiting).then(|| if failed { danger() } else { accent() });
        Some(
            // design: hovering shows the jobs' card, which says what they are.
            circle_button("jobs-ring", "Activity", theme::BUTTON_HEIGHT)
                .relative()
                .cursor_pointer()
                .hover(|s| s.bg(content(0.08)))
                .child(theme::ring(progress(&shown), 14.))
                .children(badge.map(|color| {
                    div()
                        .absolute()
                        .top(px(2.))
                        .right(px(2.))
                        .size(px(6.))
                        .rounded_full()
                        .bg(color)
                })),
        )
    }

    /// Cancels or continues a job; the next check shows how it's going.
    fn ask(&mut self, request: Request, follow: bool, cx: &mut Context<Self>) {
        let Some(ops) = cx.try_global::<Operations>().map(|ops| ops.0.clone()) else {
            return;
        };
        let asked = cx
            .background_executor()
            .spawn(async move { lock(&ops).submit(Origin::Window, request) });
        cx.spawn(async move |this, cx| {
            let asked = asked.await;
            let _ = this.update(cx, |this, cx| match asked {
                Ok(outcome) => {
                    if follow {
                        this.followed.insert(outcome.op);
                    }
                    this.watch(cx);
                }
                Err(e) => {
                    this.error = Some(e);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Downloads `path`, then runs job `id` again, or says why it couldn't.
    fn download_then_retry(&mut self, path: PathBuf, id: u64, ours: bool, cx: &mut Context<Self>) {
        let jobs = cx.weak_entity();
        let then = Rc::new(move |_: &Path, how: Result<(), String>, cx: &mut App| {
            let _ = jobs.update(cx, |this, cx| match how {
                Ok(()) => this.ask(
                    Request::Retry {
                        job: id,
                        conflict: None,
                    },
                    ours,
                    cx,
                ),
                Err(why) => {
                    this.error = Some(why);
                    cx.notify();
                }
            });
        });
        downloads::get(cx).update(cx, |downloads, cx| downloads.download(vec![path], then, cx));
    }

    fn row(&mut self, job: &Rc<Job>, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (id, run) = (job.id, job.run);
        let ours = job.origin == Origin::Window;
        let answer = |conflict| Request::Retry { job: id, conflict };
        // A copy refused because a source isn't downloaded offers to
        // download it, and runs again once it's here.
        let refused = match job.state {
            State::Failed | State::Interrupted => {
                job.tasks.iter().find_map(|task| match &task.done {
                    Some(Done::Failed(why)) => cloud::refused(why),
                    _ => None,
                })
            }
            _ => None,
        };
        let downloads = downloads::get(cx);
        if self._downloads.is_none() {
            self._downloads = Some(cx.observe(&downloads, |_, _, cx| cx.notify()));
        }
        let downloading = refused
            .as_ref()
            .is_some_and(|path| downloads.read(cx).state(path) == Some(&DownloadState::Running));
        let buttons: Vec<(&'static str, Request)> = match job.state {
            State::Waiting => vec![
                ("Skip", answer(Some(Conflict::Skip))),
                ("Keep Both", answer(Some(Conflict::KeepBoth))),
                ("Replace", answer(Some(Conflict::Replace))),
            ],
            State::Failed | State::Interrupted => vec![("Retry", answer(None))],
            _ => Vec::new(),
        };
        let close = match job.state {
            State::Queued | State::Running | State::Waiting => Some("Cancel"),
            State::Failed | State::Interrupted => Some("Dismiss"),
            _ => None,
        };
        let detail: Option<(String, Hsla)> = match job.state {
            State::Waiting => job
                .tasks
                .iter()
                .rev()
                .find(|task| task.done.is_some())
                .map(|task| {
                    let taken = format!(
                        "{} is already in {}",
                        item_name(task),
                        folder_name(&job.into)
                    );
                    (taken, content(0.65))
                }),
            State::Failed | State::Interrupted => job
                .tasks
                .iter()
                .find_map(|task| match &task.done {
                    Some(Done::Failed(why)) => Some(why),
                    _ => None,
                })
                .map(|why| {
                    let folders = job
                        .tasks
                        .iter()
                        .filter_map(|task| task.source.parent())
                        .chain([job.into.as_path()]);
                    (short_reason(why, folders), danger())
                }),
            _ => None,
        };
        let mut caption = Vec::new();
        if job.state.active() && job.total_bytes > 0 {
            caption.push(format!(
                "{} of {}",
                format_bytes(job.bytes),
                format_bytes(job.total_bytes)
            ));
        }
        if job.state.active() && matches!(job.kind, JobKind::Trash | JobKind::Erase) {
            let gone = match job.kind {
                JobKind::Erase => erased(job),
                _ => ended(job),
            };
            let gone = grouped(gone as u64);
            caption.push(format!("{gone} of {}", items(job.tasks.len())));
        }
        if let Origin::Agent { client } = &job.origin {
            caption.push(client.clone().unwrap_or_else(|| "An agent".into()));
        }
        // A job of several items names the one it's on, and can list them.
        let many = job.tasks.len() > 1;
        let now = current(job)
            .filter(|_| many)
            .map(|ix| plain_name(&job.tasks[ix]));
        let listed = self.listed.get(&id).map(|listed| listed.scroll.clone());
        let bar = matches!(job.state, State::Queued | State::Running | State::Completed);
        let about =
            div()
                .px_2()
                .py_2()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_size(px(theme::TEXT_BODY))
                        .child(div().flex_1().min_w_0().truncate().child(title(job)))
                        .children(close.map(|label| {
                            theme::tip(
                                row_icon_button(
                                    ElementId::NamedInteger("job-close".into(), id),
                                    label,
                                    "cancel-01",
                                    content(0.55),
                                ),
                                label,
                            )
                            // Its glyph, not its circle, ends on the bar's edge.
                            .mr(px(-4.))
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if label == "Cancel" {
                                        this.ask(Request::Cancel { job: id }, false, cx);
                                    } else {
                                        this.dismissed.insert(run);
                                        cx.notify();
                                    }
                                },
                            ))
                        })),
                )
                .when(!caption.is_empty() || now.is_some(), |d| {
                    let mut said = caption.join(" · ");
                    if now.is_some() && !said.is_empty() {
                        said.push_str(" ·");
                    }
                    d.child(
                        div()
                            .flex()
                            .gap_1()
                            .text_size(px(theme::TEXT_CAPTION))
                            .text_color(content(0.65))
                            .when(!said.is_empty(), |d| {
                                d.child(div().flex_shrink_0().child(said))
                            })
                            .children(now.map(|name| {
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(content(1.))
                                    .child(name)
                            })),
                    )
                })
                .when(bar, |d| {
                    let fraction = progress(&[job]);
                    d.child(progress_track().child(progress_fill(fraction)))
                })
                .children(detail.map(|(text, color)| {
                    div()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(color)
                        .truncate()
                        .child(text)
                }))
                .when(!buttons.is_empty(), |d| {
                    let download = refused.map(|path| {
                        let look = match downloading {
                            true => ButtonLook::Disabled,
                            false => ButtonLook::Secondary,
                        };
                        let label = match downloading {
                            true => "Downloading…",
                            false => "Download",
                        };
                        text_button(
                            ElementId::NamedInteger("job-download".into(), id),
                            label,
                            look,
                        )
                        .debug_selector(|| "job-download".into())
                        .when(!downloading, |d| {
                            d.on_click(cx.listener(move |this, _, _, cx| {
                                this.download_then_retry(path.clone(), id, ours, cx)
                            }))
                        })
                    });
                    d.child(div().flex().gap_1().children(download).children(
                        buttons.into_iter().map(|(label, request)| {
                            text_button(
                                ElementId::NamedInteger(label.into(), id),
                                label,
                                ButtonLook::Secondary,
                            )
                            .debug_selector(move || format!("job-{label}"))
                            .on_click(cx.listener(
                                move |this, _, _, cx| this.ask(request.clone(), ours, cx),
                            ))
                        }),
                    ))
                });
        let open = listed.is_some();
        let label = if open { "Hide Items" } else { "Show Items" };
        div()
            .flex()
            .flex_col()
            .child(about)
            .when(many, |d| {
                d.child(
                    theme::row_slot(ElementId::NamedInteger("job-items".into(), id))
                        .role(Role::Button)
                        .aria_label(label)
                        .debug_selector(|| "job-items".into())
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle_items(id, cx)))
                        .child(
                            theme::row(false).justify_between().child(label).child(
                                icon(
                                    if open {
                                        "chevron-down-hi"
                                    } else {
                                        "chevron-right"
                                    },
                                    12.,
                                )
                                .text_color(content(0.55)),
                            ),
                        ),
                )
            })
            .children(listed.map(|scroll| self.items(job, &scroll, cx)))
    }

    /// A job's items, each with how it's going. Only the rows on screen are
    /// built, however many there are.
    fn items(
        &self,
        job: &Rc<Job>,
        scroll: &UniformListScrollHandle,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let (id, count) = (job.id, job.tasks.len());
        let job = job.clone();
        uniform_list(
            ElementId::NamedInteger("job-item-rows".into(), id),
            count,
            move |range, _, _| {
                let now = current(&job);
                range.map(|ix| item_row(&job, ix, now)).collect()
            },
        )
        .track_scroll(scroll)
        .h(px(count.min(ITEMS_SHOWN) as f32 * theme::ROW_HEIGHT))
        .mb(px(theme::ROW_GAP))
        .on_scroll(cx.listener(move |this, _, _, _| {
            if let Some(listed) = this.listed.get_mut(&id) {
                listed.follows = false;
            }
        }))
    }
}

/// How one of a job's items is going.
#[derive(Debug, PartialEq)]
enum Step<'a> {
    Done,
    /// The job is on it.
    Now,
    Waiting,
    /// The job stopped before it.
    Left,
    Skipped(&'a str),
    Failed(&'a str),
}

/// The item a running job is on.
fn current(job: &Job) -> Option<usize> {
    let pending = || job.tasks.iter().position(|task| task.done.is_none());
    (job.state == State::Running).then(pending).flatten()
}

/// How item `ix` of `job` is going, with `now` the item the job is on.
fn step(job: &Job, ix: usize, now: Option<usize>) -> Step<'_> {
    match &job.tasks[ix].done {
        Some(Done::To(_) | Done::Erased) => Step::Done,
        Some(Done::Skipped(why)) => Step::Skipped(why),
        Some(Done::Failed(why)) => Step::Failed(why),
        None if now == Some(ix) => Step::Now,
        // Stopped at a name that's taken, the rest wait for the answer.
        None if job.state.active() || job.state == State::Waiting => Step::Waiting,
        None => Step::Left,
    }
}

/// One item's row: a mark for done, in progress or failed, its name, and how
/// it's going, or why it was skipped or failed.
fn item_row(job: &Job, ix: usize, now: Option<usize>) -> AnyElement {
    let task = &job.tasks[ix];
    let name = plain_name(task);
    let (doing, done, _) = verbs(job);
    let step = step(job, ix, now);
    let mark = match step {
        Step::Done => Some(
            icon("check-hi", 12.)
                .text_color(content(0.55))
                .into_any_element(),
        ),
        Step::Now => Some(
            div()
                .size(px(6.))
                .rounded_full()
                .bg(accent())
                .into_any_element(),
        ),
        Step::Failed(_) => Some(
            icon("cancel-01", 12.)
                .text_color(danger())
                .into_any_element(),
        ),
        Step::Waiting | Step::Left | Step::Skipped(_) => None,
    };
    // The owner's reasons start with the path, which the row already names.
    let why = |why: &str| {
        let folders = task.source.parent().into_iter().chain([job.into.as_path()]);
        let why = short_reason(why, folders);
        match why.strip_prefix(&format!("{name}: ")) {
            Some(rest) => rest.to_string(),
            None => why,
        }
    };
    let (said, reason) = match step {
        Step::Done => (done.to_string(), false),
        Step::Now => (doing.to_string(), false),
        Step::Waiting => ("Waiting".to_string(), false),
        Step::Left => ("Not done".to_string(), false),
        Step::Skipped(reason) | Step::Failed(reason) => (why(reason), true),
    };
    let ink = match step {
        Step::Done => content(0.65),
        _ => content(1.),
    };
    div()
        .id(ix)
        .role(Role::ListItem)
        .aria_label(format!("{name}, {said}"))
        .w_full()
        .h(px(theme::ROW_HEIGHT))
        .px_2()
        .flex()
        .items_center()
        .gap_2()
        .text_size(px(theme::TEXT_BODY))
        .child(
            div()
                .w(px(12.))
                .flex_shrink_0()
                .flex()
                .justify_center()
                .children(mark),
        )
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_color(ink)
                .when(step == Step::Now, |d| {
                    d.font_weight(gpui::FontWeight::MEDIUM)
                })
                // A reason takes the room a name doesn't need.
                .map(|d| {
                    if reason {
                        d.flex_shrink_0().max_w(gpui::relative(0.5))
                    } else {
                        d.flex_1()
                    }
                })
                .child(name),
        )
        .child(
            div()
                .text_size(px(theme::TEXT_CAPTION))
                .text_color(content(0.65))
                .map(|d| {
                    if reason {
                        d.flex_1().min_w_0().truncate()
                    } else {
                        d.flex_shrink_0()
                    }
                })
                .child(said),
        )
        .into_any_element()
}

impl Render for Jobs {
    /// The popover's card; the browser places it under the ring and closes it.
    fn render(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown: Vec<Rc<Job>> = self.shown().cloned().collect();
        let note = match (&self.error, shown.is_empty()) {
            (Some(error), _) => Some((error.clone(), danger())),
            (None, true) => Some(("Nothing is running right now.".to_string(), content(0.65))),
            (None, false) => None,
        };
        let rows: Vec<_> = shown.iter().map(|job| self.row(job, cx)).collect();
        let lines = note.map(|(text, color)| {
            div()
                .px_2()
                .py_2()
                .text_size(px(theme::TEXT_SMALL))
                .text_color(color)
                .child(text)
                .into_any_element()
        });
        let height = window.viewport_size().height - px(theme::TITLE_BAR_HEIGHT + 16.);
        menu::card(
            WIDTH,
            height,
            lines
                .into_iter()
                .chain(rows.into_iter().map(IntoElement::into_any_element)),
            false,
        )
        .id("jobs")
        .role(Role::Dialog)
        .aria_label("Activity")
    }
}

/// "Copying 3 items to Inbox", or "Copied" once it's done: what it does,
/// to what, and where.
pub fn title(job: &Job) -> String {
    if job.kind == JobKind::Erase {
        return match job.state {
            State::Completed => "Emptied the Trash",
            State::Cancelled => "Stopped emptying the Trash",
            _ => "Emptying the Trash",
        }
        .to_string();
    }
    let (doing, done, stopped) = verbs(job);
    let verb = match job.state {
        State::Completed => done,
        State::Cancelled => stopped,
        _ => doing,
    };
    if job.kind == JobKind::Compress {
        // Its one task is the item, or the folder of several.
        return match job.tasks.first() {
            Some(ops::Task {
                done: Some(Done::To(archive)),
                ..
            }) => format!("{verb} into {}", quoted(archive)),
            Some(task) if task.source != job.into => format!("{verb} {}", quoted(&task.source)),
            _ => format!("{verb} items in {}", folder_name(&job.into)),
        };
    }
    let what = match job.tasks.as_slice() {
        [one] => item_name(one),
        tasks => items(tasks.len()),
    };
    if trashes(job) {
        return format!("{verb} {what} to the Trash");
    }
    if job.kind == JobKind::Worktree {
        return format!("{verb} {what}");
    }
    // The server's side prints as `source:/path`.
    let on_server = |label: &Path| {
        let label = label.to_string_lossy();
        let (source, path) = label.split_once(':').unwrap_or((&label, ""));
        let name = path.rsplit('/').find(|part| !part.is_empty());
        (source.to_owned(), name.map(str::to_owned))
    };
    match job.transfer() {
        Some(Transfer::Upload) => match on_server(&job.into) {
            (source, Some(name)) => format!("{verb} {what} to {name} on {source}"),
            (source, None) => format!("{verb} {what} to {source}"),
        },
        Some(Transfer::Download) => {
            let source = job.tasks.first().map(|task| on_server(&task.source).0);
            let into = folder_name(&job.into);
            match source {
                Some(source) => format!("{verb} {what} from {source} to {into}"),
                None => format!("{verb} {what} to {into}"),
            }
        }
        None => format!("{verb} {what} to {}", folder_name(&job.into)),
    }
}

/// What a job does to an item, has done to it, and stopped doing.
fn verbs(job: &Job) -> (&'static str, &'static str, &'static str) {
    match job.kind {
        JobKind::Move | JobKind::Trash => ("Moving", "Moved", "Stopped moving"),
        JobKind::Compress => ("Compressing", "Compressed", "Stopped compressing"),
        JobKind::Extract => ("Extracting", "Extracted", "Stopped extracting"),
        JobKind::Erase => ("Erasing", "Erased", "Stopped erasing"),
        JobKind::Worktree => ("Removing", "Removed", "Stopped removing"),
        JobKind::Copy | JobKind::Download | JobKind::Upload => {
            ("Copying", "Copied", "Stopped copying")
        }
    }
}

/// Whether the job moves items to the Trash.
pub fn trashes(job: &Job) -> bool {
    job.kind == JobKind::Trash
}

/// How many of an Empty Trash's items are erased so far.
fn erased(job: &Job) -> usize {
    let erased = |task: &&ops::Task| task.done == Some(Done::Erased);
    job.tasks.iter().filter(erased).count()
}

/// How many of the job's items have ended, however each did.
fn ended(job: &Job) -> usize {
    job.tasks.iter().filter(|task| task.done.is_some()).count()
}

fn items(count: usize) -> String {
    match count {
        1 => "1 item".to_string(),
        n => format!("{} items", grouped(n as u64)),
    }
}

/// What an Empty Trash's toast says once it ends: how many items it erased,
/// and how many it left.
fn emptied(job: &Job) -> String {
    let (gone, all) = (erased(job), job.tasks.len());
    match job.state {
        State::Cancelled => format!(
            "Stopped emptying the Trash. {gone} of {} erased for good.",
            items(all)
        ),
        _ if gone == all => format!("Erased {} for good", items(gone)),
        _ if gone == 0 => "Nothing in the Trash was erased.".to_string(),
        _ if all - gone == 1 => format!("Erased {} for good. 1 wasn't erased.", items(gone)),
        _ => format!(
            "Erased {} for good. {} weren't erased.",
            items(gone),
            grouped((all - gone) as u64)
        ),
    }
}

/// What a job's toast says once it ends: its title, and for a stopped one
/// what it left in the Trash.
pub fn report(job: &Job) -> String {
    if job.kind == JobKind::Erase {
        return emptied(job);
    }
    if trashes(job) && job.state == State::Cancelled {
        let went = job
            .tasks
            .iter()
            .filter(|task| matches!(task.done, Some(Done::To(_))))
            .count();
        return format!(
            "Stopped moving to the Trash. {} of {} moved.",
            grouped(went as u64),
            items(job.tasks.len())
        );
    }
    let said = title(job);
    // Core's words for an unfinished item it trashed, the only way a task
    // says so.
    let trashed = job.tasks.iter().any(
        |task| matches!(&task.done, Some(Done::Failed(why)) if why.contains("went to the Trash")),
    );
    if job.state == State::Cancelled && trashed {
        format!("{said}. What was partway went to the Trash.")
    } else {
        said
    }
}

/// The name an item takes where it goes, quoted.
fn item_name(task: &ops::Task) -> String {
    format!("\"{}\"", plain_name(task))
}

/// The name an item takes where it goes.
fn plain_name(task: &ops::Task) -> String {
    match &task.name {
        Some(name) => name.clone(),
        None => task.source.file_name().map_or_else(
            || task.source.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        ),
    }
}

pub fn quoted(path: &Path) -> String {
    format!("\"{}\"", monodrive_core::paths::name(path))
}

fn folder_name(folder: &Path) -> String {
    folder.file_name().map_or_else(
        || monodrive_core::paths::abbreviate(folder),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// How far `jobs` have got together: by bytes, or by items when there are
/// no bytes to count.
fn progress(jobs: &[&Job]) -> f32 {
    let (bytes, total) = jobs.iter().fold((0, 0), |(bytes, total), job| {
        (bytes + job.bytes, total + job.total_bytes)
    });
    let fraction = if total > 0 {
        bytes as f32 / total as f32
    } else {
        let (done, items) = jobs.iter().fold((0, 0), |(done, items), job| {
            let finished = job.tasks.iter().filter(|task| task.done.is_some()).count();
            (done + finished, items + job.tasks.len())
        });
        if items == 0 {
            1.
        } else {
            done as f32 / items as f32
        }
    };
    fraction.clamp(0., 1.)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use monodrive_core::ops::Task as Item;
    use std::sync::{Arc, Mutex};

    fn job(id: u64, state: State, started: u64) -> Job {
        run(id, id, state, started)
    }

    /// Run `run` of job `id`.
    fn run(id: u64, run: u64, state: State, started: u64) -> Job {
        Job {
            id,
            kind: JobKind::Copy,
            title: "Copy".into(),
            origin: Origin::Agent { client: None },
            into: "/Users/me/Inbox".into(),
            state,
            tasks: vec![Item {
                source: "/Users/me/draft.txt".into(),
                done: None,
                name: None,
            }],
            bytes: 0,
            total_bytes: 0,
            started,
            run,
            undoable: false,
        }
    }

    /// An Empty Trash of items that ended, or haven't, as `done` says.
    fn emptying(state: State, done: Vec<Option<Done>>) -> Job {
        let tasks = done.into_iter().enumerate().map(|(ix, done)| Item {
            source: format!("/Users/me/.Trash/item {ix}").into(),
            done,
            name: None,
        });
        Job {
            kind: JobKind::Erase,
            title: "Empty Trash".into(),
            tasks: tasks.collect(),
            ..job(7, state, 150)
        }
    }

    #[test]
    fn each_item_says_how_it_is_going_and_only_a_running_job_is_on_one() {
        let skipped = || Some(Done::Skipped("swapped".into()));
        let ended = vec![Some(Done::Erased), skipped(), None, None];
        let running = emptying(State::Running, ended.clone());
        let now = current(&running);
        assert_eq!(now, Some(2));
        let steps: Vec<Step> = (0..4).map(|ix| step(&running, ix, now)).collect();
        assert_eq!(
            steps,
            [
                Step::Done,
                Step::Skipped("swapped"),
                Step::Now,
                Step::Waiting
            ]
        );
        // Queued, nothing is in progress yet; cancelled, what's left isn't
        // waiting for anything.
        let queued = emptying(State::Queued, ended.clone());
        assert_eq!(current(&queued), None);
        assert_eq!(step(&queued, 2, None), Step::Waiting);
        let cancelled = emptying(State::Cancelled, ended);
        assert_eq!(current(&cancelled), None);
        assert_eq!(step(&cancelled, 2, None), Step::Left);
        let failed = emptying(State::Failed, vec![Some(Done::Failed("locked".into()))]);
        assert_eq!(step(&failed, 0, None), Step::Failed("locked"));
    }

    #[gpui::test]
    fn show_items_lists_a_job_until_it_is_hidden_or_the_job_has_gone(cx: &mut TestAppContext) {
        let jobs = cx.new(|_| Jobs {
            since: 100,
            ..Jobs::default()
        });
        let listed = |cx: &mut TestAppContext| jobs.read_with(cx, |jobs, _| jobs.listed.len());
        let running = emptying(State::Running, vec![Some(Done::Erased), None, None]);
        jobs.update(cx, |jobs, cx| {
            jobs.take(Ok(vec![running.clone()]), cx);
            jobs.toggle_items(7, cx);
        });
        assert_eq!(listed(cx), 1);
        // The next check keeps the list open; the job leaving closes it.
        jobs.update(cx, |jobs, cx| jobs.take(Ok(vec![running]), cx));
        assert_eq!(listed(cx), 1);
        jobs.update(cx, |jobs, cx| jobs.toggle_items(7, cx));
        assert_eq!(listed(cx), 0);
        jobs.update(cx, |jobs, cx| {
            jobs.toggle_items(7, cx);
            jobs.take(Ok(Vec::new()), cx);
        });
        assert_eq!(listed(cx), 0);
    }

    #[gpui::test]
    fn the_ring_shows_new_jobs_until_they_have_finished(cx: &mut TestAppContext) {
        let jobs = cx.new(|_| Jobs {
            since: 100,
            ..Jobs::default()
        });
        let shown = |cx: &mut TestAppContext| jobs.read_with(cx, |jobs, _| jobs.ring().is_some());
        let take = |list: Vec<Job>, cx: &mut TestAppContext| {
            jobs.update(cx, |jobs, cx| jobs.take(Ok(list), cx));
        };
        // A failure from before the window opened isn't news.
        take(vec![job(1, State::Failed, 50)], cx);
        assert!(!shown(cx));
        take(vec![job(2, State::Running, 150)], cx);
        assert!(shown(cx));
        // One that failed before any check saw it going stays, as does one
        // that finished: until it's dismissed, and for a few seconds.
        take(vec![job(3, State::Failed, 150)], cx);
        cx.executor().advance_clock(LINGER);
        assert!(shown(cx));
        take(vec![job(4, State::Completed, 150)], cx);
        assert!(shown(cx));
        cx.executor().advance_clock(LINGER);
        assert!(!shown(cx));
        // Continued in the same second, it's another run, with its own stay.
        take(vec![run(4, 9, State::Completed, 150)], cx);
        assert!(shown(cx));
        cx.executor().advance_clock(LINGER);
        assert!(!shown(cx));
    }

    #[gpui::test]
    fn an_agent_job_queued_while_the_window_checks_still_shows(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let paths = ops::Paths {
            state: dir.path().join("state"),
            settings: dir.path().join("settings.json"),
            trash: dir.path().join("Trash"),
        };
        let owner = ops::Owner::bind(paths.clone()).unwrap();
        let serving = std::thread::spawn(move || owner.serve());
        let window = ops::Client::new(paths.clone(), None);
        cx.update(|cx| cx.set_global(Operations(Arc::new(Mutex::new(window)))));
        let (draft, inbox) = (dir.path().join("draft.txt"), dir.path().join("Inbox"));
        std::fs::write(&draft, "draft").unwrap();
        std::fs::create_dir(&inbox).unwrap();
        let jobs = cx.new(|_| Jobs::new());
        // The window asks, and the owner answers before the agent's copy.
        jobs.update(cx, |jobs, cx| jobs.watch(cx));
        cx.executor().tick();
        cx.executor().tick();
        let mut agent = ops::Client::new(paths, None);
        let copy = Request::Copy {
            paths: vec![draft],
            into: inbox,
            conflict: Conflict::default(),
        };
        agent.submit(Origin::Agent { client: None }, copy).unwrap();
        // The copy's journal change reaches the window before that answer.
        jobs.update(cx, |jobs, cx| jobs.poke(cx));
        cx.run_until_parked();
        let listed = |cx: &mut TestAppContext| jobs.read_with(cx, |jobs, _| jobs.jobs.len());
        assert_eq!(listed(cx), 0);
        cx.executor().advance_clock(CHECK);
        cx.run_until_parked();
        assert_eq!(listed(cx), 1);
        drop(agent);
        cx.update(|cx| drop(cx.remove_global::<Operations>()));
        serving.join().unwrap().unwrap();
    }
}
