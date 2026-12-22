//! "Follow the window in front": more PCs connected next to the main session, with the microphone and webcam going to
//! the one whose VM or remote-desktop window is in front.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crosswire_core::follow;
use crosswire_core::session::{self, SessionHandle};
use crosswire_core::wire::StreamKind;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::sessions::{build_config, with_port, StreamArg};
use crate::state::AppState;

const KINDS: [StreamKind; 3] = [StreamKind::SystemAudio, StreamKind::Microphone, StreamKind::Camera];

fn kind_slot(kind: StreamKind) -> usize {
    match kind {
        StreamKind::SystemAudio => 0,
        StreamKind::Microphone => 1,
        StreamKind::Camera => 2,
    }
}

/// Which PCs are connected, and which one gets the microphone and webcam (see `crosswire_core::follow`). The others
/// keep their connection with the microphone silent and the webcam off, so switching is instant.
#[derive(Default)]
pub struct Follow {
    on: bool,
    /// Received sound plays from every connected PC, not only from the one in front.
    hear_all: bool,
    /// While no connected PC's window is in front, none gets the microphone and webcam (otherwise the last one
    /// keeps them, so a call goes on while you look something up on this PC).
    only_in_front: bool,
    /// The connection in front: 0 is the main session, others are extra connections. `None`: none yet.
    front: Option<u32>,
    /// PC name -> the title of the window the user linked to it (kept in `follow-windows.json`).
    links: HashMap<String, String>,
    /// Waiting for the user to click the window to link to this PC.
    picking: Option<Pick>,
    /// The main session's PC, once it is known.
    main_peer: Option<String>,
    extras: Vec<Extra>,
    next_id: u32,
    /// What the mute buttons say; applies to every connection.
    user_muted: [bool; 3],
}

/// "Pick its window": the next window to come to the front is linked to `peer`.
#[derive(Clone)]
struct Pick {
    peer: String,
    since: Instant,
    /// The window in front when the button was pressed (normally Crosswire's own): not the one meant.
    before: Option<follow::Foreground>,
}

/// A connection made next to the main session.
struct Extra {
    id: u32,
    /// The saved PC's name, shown until the PC tells its own.
    name: String,
    peer: Option<String>,
    state: &'static str,
    handle: SessionHandle,
}

impl Follow {
    /// What the mute button of a stream says.
    pub fn set_user_muted(&mut self, kind: StreamKind, muted: bool) {
        self.user_muted[kind_slot(kind)] = muted;
    }

    /// The main session's PC (`None`: it ended). Returns whether that is news.
    pub fn set_main_peer(&mut self, peer: Option<String>) -> bool {
        std::mem::replace(&mut self.main_peer, peer.clone()) != peer
    }

    /// Use another device for one stream of every extra connection.
    pub fn set_device(&self, kind: StreamKind, device_id: Option<&str>) {
        for e in &self.extras {
            e.handle.set_device(kind, device_id.map(str::to_string));
        }
    }

    /// The main session ends, and every extra connection with it.
    pub fn end_all(&mut self) {
        for e in self.extras.drain(..) {
            e.handle.stop();
        }
        self.main_peer = None;
        self.front = None;
        self.picking = None;
        self.user_muted = [false; 3];
    }

    /// Does connection `id` get the microphone and webcam now?
    fn in_front(&self, id: u32) -> bool {
        if !self.on {
            return true;
        }
        match self.front {
            Some(front) => front == id,
            None => !self.only_in_front && id == 0,
        }
    }

    fn muted(&self, id: u32, kind: StreamKind) -> bool {
        self.user_muted[kind_slot(kind)] || (!self.in_front(id) && !(kind == StreamKind::SystemAudio && self.hear_all))
    }
}

/// What came of "Pick its window" (see [`Follow::pick`]).
enum Picked {
    Nothing,
    /// The user did not click a window in time.
    GaveUp,
    /// A window was linked; these are all the links now.
    Linked(HashMap<String, String>),
}

impl Follow {
    /// While a window is being picked: link the one that came to the front, unless it is Crosswire's own (`mine`).
    fn pick(&mut self, win: &follow::Foreground, mine: bool) -> Picked {
        let Some(pick) = &self.picking else {
            return Picked::Nothing;
        };
        if pick.since.elapsed() > PICK_TIME {
            self.picking = None;
            return Picked::GaveUp;
        }
        let title = win.title.trim();
        if mine || title.is_empty() || pick.before.as_ref() == Some(win) {
            return Picked::Nothing;
        }
        self.links.insert(pick.peer.clone(), title.to_string());
        self.picking = None;
        Picked::Linked(self.links.clone())
    }

    /// Find out which PC the window in front shows. Returns whether that changed.
    fn update_front(&mut self, win: &follow::Foreground, mine: bool) -> bool {
        let connected: Vec<(u32, &str)> = self
            .main_peer
            .iter()
            .map(|p| (0, p.as_str()))
            .chain(self.extras.iter().filter_map(|e| Some((e.id, e.peer.as_deref()?))))
            .collect();
        let candidates: Vec<follow::Candidate> = connected
            .iter()
            .map(|(_, name)| follow::Candidate {
                peer: name,
                link: self.links.get(*name).map(String::as_str),
            })
            .collect();
        let front = match follow::match_window(win, &candidates) {
            Some(i) => Some(connected[i].0),
            // Crosswire's own window and, unless asked otherwise, other programs leave things as they are.
            None if !mine && self.only_in_front => None,
            None => self.front,
        };
        std::mem::replace(&mut self.front, front) != front
    }
}

/// Apply the mute buttons and, with "Follow the window in front", who is in front, to every connection.
pub fn apply_mutes(state: &AppState) {
    let main = state.session.lock().unwrap();
    let f = state.follow.lock().unwrap();
    for kind in KINDS {
        if let Some(h) = main.as_ref() {
            h.set_muted(kind, f.muted(0, kind));
        }
        for e in &f.extras {
            e.handle.set_muted(kind, f.muted(e.id, kind));
        }
    }
}

/// One connection as the window shows it in the "follow" strip.
#[derive(Clone, serde::Serialize)]
struct FollowConn {
    /// 0: the main session.
    id: u32,
    name: String,
    /// "connecting", "reconnecting" or "live".
    state: &'static str,
    /// A window is linked to it.
    linked: bool,
    front: bool,
    /// Waiting for the user to click its window.
    picking: bool,
}

#[derive(Clone, serde::Serialize)]
struct FollowState {
    on: bool,
    conns: Vec<FollowConn>,
}

/// Tell the window who is connected and who is in front ("follow-state").
pub fn push_follow(app: &AppHandle) {
    let state = app.state::<AppState>();
    let f = state.follow.lock().unwrap();
    let conn = |id: u32, name: &str, state: &'static str| FollowConn {
        id,
        name: name.to_string(),
        state,
        linked: f.links.contains_key(name),
        front: f.in_front(id),
        picking: f.picking.as_ref().is_some_and(|p| p.peer == name),
    };
    let mut conns: Vec<FollowConn> = f.main_peer.iter().map(|p| conn(0, p, "live")).collect();
    conns.extend(
        f.extras
            .iter()
            .map(|e| conn(e.id, e.peer.as_deref().unwrap_or(&e.name), e.state)),
    );
    let _ = app.emit_to("main", "follow-state", FollowState { on: f.on, conns });
}

fn links_file(app: &AppHandle) -> Option<std::path::PathBuf> {
    Some(app.path().app_config_dir().ok()?.join("follow-windows.json"))
}

fn load_links(app: &AppHandle) -> HashMap<String, String> {
    links_file(app)
        .and_then(|f| std::fs::read(f).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_links(app: &AppHandle, links: &HashMap<String, String>) {
    if let (Some(file), Ok(json)) = (links_file(app), serde_json::to_vec_pretty(links)) {
        let _ = std::fs::create_dir_all(file.parent().unwrap_or(&file));
        let _ = std::fs::write(file, json);
    }
}

/// How long "Pick its window" waits for a click on another window.
const PICK_TIME: Duration = Duration::from_secs(15);

/// Watch which window is in front (a few times a second, only while "Follow the window in front" is on or a
/// window is being picked) and give the microphone and webcam to the PC it shows.
pub fn watch_focus(app: AppHandle) {
    app.state::<AppState>().follow.lock().unwrap().links = load_links(&app);
    let spawned = std::thread::Builder::new().name("follow-focus".into()).spawn(move || {
        let own = std::process::id();
        loop {
            std::thread::sleep(Duration::from_millis(150));
            let state = app.state::<AppState>();
            {
                let f = state.follow.lock().unwrap();
                if f.picking.is_none() && !(f.on && (f.main_peer.is_some() || !f.extras.is_empty())) {
                    continue;
                }
            }
            let Some(win) = follow::foreground() else { continue };
            let mine = win.pid == own;
            let (picked, moved) = {
                let mut f = state.follow.lock().unwrap();
                (f.pick(&win, mine), f.on && f.update_front(&win, mine))
            };
            if let Picked::Linked(links) = &picked {
                save_links(&app, links);
            }
            if moved {
                apply_mutes(&state);
            }
            if moved || !matches!(picked, Picked::Nothing) {
                push_follow(&app);
            }
        }
    });
    if let Err(e) = spawned {
        tracing::warn!("cannot follow the window in front: {e}");
    }
}

/// Events of an extra connection: the strip shows its state, problems go to the activity list ("follow-note").
fn forward_extra(app: AppHandle, id: u32) -> tokio::sync::mpsc::UnboundedSender<session::SessionEvent> {
    use session::SessionEvent as Ev;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Ev>();
    tauri::async_runtime::spawn(async move {
        while let Some(ev) = rx.recv().await {
            let state = app.state::<AppState>();
            let mut note = None;
            let mut gone = false;
            {
                let mut f = state.follow.lock().unwrap();
                let Some(i) = f.extras.iter().position(|e| e.id == id) else {
                    continue;
                };
                let e = &mut f.extras[i];
                let name = e.peer.clone().unwrap_or_else(|| e.name.clone());
                match ev {
                    Ev::Connecting => e.state = "connecting",
                    Ev::Reconnecting { .. } => e.state = "reconnecting",
                    Ev::Negotiating { peer, .. } => e.peer = Some(peer),
                    Ev::Streaming { peer } => {
                        e.peer = Some(peer);
                        e.state = "live";
                    }
                    Ev::Warning { message } => note = Some(("warn", format!("{name}: {message}"))),
                    Ev::Error { message } => note = Some(("error", format!("{name}: {message}"))),
                    Ev::Stopped { .. } => {
                        f.extras.remove(i);
                        if f.front == Some(id) {
                            f.front = None;
                        }
                        gone = true;
                    }
                    _ => continue,
                }
            }
            if gone {
                apply_mutes(&state);
            }
            if let Some((level, message)) = note {
                let _ = app.emit_to(
                    "main",
                    "follow-note",
                    serde_json::json!({ "level": level, "message": message }),
                );
            }
            push_follow(&app);
        }
    });
    tx
}

/// "Follow the window in front" and its two options. Switching it off ends the extra connections.
#[tauri::command]
pub fn set_follow(app: AppHandle, state: State<'_, AppState>, on: bool, hear_all: bool, only_in_front: bool) {
    let extras = {
        let mut f = state.follow.lock().unwrap();
        f.on = on;
        f.hear_all = hear_all;
        f.only_in_front = only_in_front;
        if !on {
            f.picking = None;
            f.front = None;
            std::mem::take(&mut f.extras)
        } else {
            Vec::new()
        }
    };
    for e in extras {
        e.handle.stop();
    }
    apply_mutes(&state);
    push_follow(&app);
}

/// Connect to one more PC next to the main session, with the same set-up. Returns its id in the strip.
#[tauri::command]
pub async fn add_connection(
    app: AppHandle,
    state: State<'_, AppState>,
    streams: Vec<StreamArg>,
    addr: String,
    pin: String,
    name: String,
) -> Result<u32, String> {
    if state.session.lock().unwrap().is_none() {
        return Err("Connect to the first PC before adding another.".into());
    }
    if !state.follow.lock().unwrap().on {
        return Err("Switch on \"Follow the window in front\" in the settings first.".into());
    }
    let cfg = build_config(&app, streams, &state.tuning);
    let id = {
        // Held while it starts, so its first events find it in the list.
        let mut f = state.follow.lock().unwrap();
        f.next_id += 1;
        let id = f.next_id;
        let handle = session::start_connect(
            cfg,
            with_port(addr),
            pin.trim().to_string(),
            forward_extra(app.clone(), id),
        );
        // Muted before its streams start: it is not in front yet.
        for kind in KINDS {
            handle.set_muted(kind, f.muted(id, kind));
        }
        f.extras.push(Extra {
            id,
            name,
            peer: None,
            state: "connecting",
            handle,
        });
        id
    };
    push_follow(&app);
    Ok(id)
}

/// End one extra connection.
#[tauri::command]
pub fn stop_connection(app: AppHandle, state: State<'_, AppState>, id: u32) {
    let gone = {
        let mut f = state.follow.lock().unwrap();
        let i = f.extras.iter().position(|e| e.id == id);
        if f.front == Some(id) {
            f.front = None;
        }
        i.map(|i| f.extras.remove(i))
    };
    if let Some(e) = gone {
        e.handle.stop();
    }
    apply_mutes(&state);
    push_follow(&app);
}

/// Link a PC to the next window the user clicks (within 15 seconds), or (`peer` empty) stop waiting.
#[tauri::command]
pub fn pick_window(app: AppHandle, state: State<'_, AppState>, peer: String) {
    let before = follow::foreground();
    state.follow.lock().unwrap().picking = (!peer.is_empty()).then(|| Pick {
        peer,
        since: Instant::now(),
        before,
    });
    push_follow(&app);
}

/// Forget the window linked to a PC (it is then found by its name in VM and remote-desktop windows again).
#[tauri::command]
pub fn forget_window(app: AppHandle, state: State<'_, AppState>, peer: String) {
    let links = {
        let mut f = state.follow.lock().unwrap();
        f.links.remove(&peer);
        f.links.clone()
    };
    save_links(&app, &links);
    push_follow(&app);
}

/// The window asks for the strip again (after it loaded).
#[tauri::command]
pub fn follow_state(app: AppHandle) {
    push_follow(&app);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(title: &str) -> follow::Foreground {
        follow::Foreground {
            pid: 1,
            exe: "vmconnect.exe".into(),
            title: title.into(),
        }
    }

    fn following(main: &str) -> Follow {
        Follow {
            on: true,
            main_peer: Some(main.into()),
            ..Default::default()
        }
    }

    #[test]
    fn the_pc_in_front_gets_the_microphone() {
        let mut f = following("LAB-A");
        assert!(
            !f.muted(0, StreamKind::Microphone),
            "the main session has it until another PC is in front"
        );
        assert!(f.muted(1, StreamKind::Microphone));
        assert!(f.update_front(&window("LAB-A on HOST - Virtual Machine Connection"), false));
        assert_eq!(f.front, Some(0));
        // Another program: the last PC keeps it, or nobody has it if the user chose that.
        let other = follow::Foreground {
            pid: 2,
            exe: "notepad.exe".into(),
            title: "notes".into(),
        };
        assert!(!f.update_front(&other, false));
        f.only_in_front = true;
        assert!(!f.update_front(&other, true), "Crosswire's own window changes nothing");
        assert!(f.update_front(&other, false));
        assert!(f.muted(0, StreamKind::Microphone));
        f.hear_all = true;
        assert!(!f.muted(0, StreamKind::SystemAudio));
        f.user_muted[kind_slot(StreamKind::SystemAudio)] = true;
        assert!(f.muted(0, StreamKind::SystemAudio), "the mute button always wins");
    }

    #[test]
    fn picking_links_the_next_window() {
        let mut f = following("LAB-A");
        let (own, vm) = (window("Crosswire"), window(" My machine "));
        assert!(matches!(f.pick(&vm, false), Picked::Nothing), "nobody asked");
        f.picking = Some(Pick {
            peer: "LAB-A".into(),
            since: Instant::now(),
            before: Some(own.clone()),
        });
        assert!(matches!(f.pick(&own, true), Picked::Nothing));
        assert!(matches!(f.pick(&vm, false), Picked::Linked(_)));
        assert_eq!(f.links["LAB-A"], "My machine");
        assert!(f.picking.is_none());
    }
}
