//! The bar, and everything that rises out of it.

mod breadd;
mod colours;
mod find;
mod habits;
mod hints;
mod host;
mod keep;
mod knead;
mod notices;
mod pick;
mod record;
mod scenes;
mod shell;
mod sums;
mod system;
mod web;

use anyhow::Result;
use knead_ipc::Event;

slint::include_modules!();

pub enum Message {
    Knead(Event),
    /// Knead closed the connection.
    Gone,
    /// Something was clicked or chosen.
    Run(String),
    Edit(String, String),
    Slide(String, f32),
    /// The mouse did something, and where.
    At(String, f32, f32),
    /// What to capture, and the screen as it was.
    Frame(String, Result<image::RgbImage, String>),
    /// A capture was saved, or not.
    Shot {
        title: String,
        size: (u32, u32),
        kept: Result<std::path::PathBuf, String>,
        copy_only: bool,
    },
    /// breadd is there, with these widgets, or it is not.
    Breadd(Option<Vec<serde_json::Value>>),
    /// breadd saw something happen: its name, and what is known about it.
    Happened(String, serde_json::Value),
    /// A reminder went off.
    Due(keep::Due),
    /// A rule ran: what it did, why, and the command that takes it back.
    Ran(String, String, Option<String>),
    /// Where a recording was saved, or nothing if it failed.
    Recorded(Option<std::path::PathBuf>),
    /// Something was dropped on the bar: what kind, and the thing itself.
    Dropped(String, Vec<u8>),
    /// Something that could be dropped here is above the bar, or has left.
    DragOver(bool),
    /// A drag from here is over, and whether an app took it.
    DragEnded(bool),
    /// What rules did, why, and when. Or why breadd cannot say.
    Past(Result<Vec<(String, String, String)>, String>),
    /// A wallpaper to choose from.
    Paper(std::path::PathBuf, image::RgbImage),
    /// New colours are in place, or why not.
    Coloured(Option<String>),
    /// The text found in a capture.
    Lines(std::path::PathBuf, Result<Vec<shell::Line>, String>),
    /// An app wants to share something: what there is, and who asked.
    Offered(Result<(Vec<pick::Card>, std::os::unix::net::UnixStream), String>),
    /// A screen has come or gone.
    Screens,
    /// The bar was clicked, with the middle of what was clicked.
    Bar(String, f32),
    Changed(system::Topic),
    Sound(Option<system::Sound>),
    Wifi(system::Wifi),
    Bluetooth(bool, Vec<system::Device>),
    Media(Option<system::Media>),
    Brightness(Option<f32>),
    /// The brightness was just changed, by a key or by anything else.
    Lit(f32),
    Apps(Vec<find::App>),
    /// The query these are for, and what was found.
    Files(String, Vec<find::Hit>),
    /// Tabs, bookmarks and visited pages, for what was typed.
    Web(String, Vec<find::Hit>),
    /// How a desktop for agents looks now.
    Desk(String, Result<shell::Seen, String>),
    /// What breadweb is downloading.
    Downloads(Vec<web::Download>),
    /// Why joining a network failed, or nothing if it worked.
    Joined(String, Option<String>),
    Notice(notices::Notice),
    CloseNotice(u32),
    Tick(shell::Tick),
}

#[derive(Clone)]
pub struct Sender(calloop::channel::Sender<Message>);

pub struct Closed;

impl Sender {
    pub fn send(&self, message: Message) -> Result<(), Closed> {
        self.0.send(message).map_err(|_| Closed)
    }

    pub fn changed(&self, topic: system::Topic) -> Result<(), Closed> {
        self.send(Message::Changed(topic))
    }

    /// Do something slow elsewhere, and send what it returns.
    pub fn job(&self, work: impl FnOnce() -> Message + Send + 'static) {
        let to = self.clone();
        std::thread::spawn(move || to.send(work()));
    }
}

/// By default the allocator holds on to big blocks once it has seen a few, so
/// one screenshot would cost tens of megabytes for good.
fn give_memory_back() {
    // SAFETY: called before there are any other threads.
    unsafe {
        libc::mallopt(libc::M_MMAP_THRESHOLD, 256 * 1024);
        libc::mallopt(libc::M_ARENA_MAX, 2);
    }
}

/// Let breadd know of a panic, so that the user can report it. The message stays
/// out of it, since it can quote what the user has open.
fn report_panics() {
    use bread_utils::bug::panic::{Config, configure};
    configure(Config {
        app: "shell".into(),
        version: Some(env!("CARGO_PKG_VERSION").into()),
        socket: bread_shared::resolve_socket_path(),
        include_message: false,
    });
}

fn main() -> Result<()> {
    give_memory_back();
    report_panics();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("BREAD_SHELL_LOG")
                .unwrap_or_else(|_| "bread_shell=info,warn".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    let mut args = std::env::args();
    let called = args.next().unwrap_or_default();
    let args: Vec<String> = args.collect();
    if called.rsplit('/').next() == Some(pick::NAME) {
        return pick::run(&args);
    }
    if let [verb, file] = &args[..]
        && verb == "record"
    {
        return record::run(file);
    }
    let (sender, messages) = calloop::channel::channel();
    let sender = Sender(sender);
    knead::listen(sender.clone());
    host::run(messages, sender.clone(), |host| {
        shell::Shell::start(host, sender)
    })
}
