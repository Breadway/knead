//! Locks the screen before the computer sleeps. The login manager is asked to
//! wait until the lock is really on the screen.

use std::time::Duration;

use smithay::reexports::calloop::{
    LoopHandle,
    channel::{Event, Sender, channel},
    timer::TimeoutAction,
};
use tracing::{info, warn};
use zbus::{
    blocking::{Connection, Proxy},
    zvariant::OwnedFd,
};

use crate::state::Knead;

/// Sleep is only held up while this is kept, and for 5 seconds at most.
type Hold = Option<OwnedFd>;

/// Let the computer sleep by then, even if the locker is stuck. Until there is
/// a locker, a locked Knead shows nothing at all.
const LATEST: Duration = Duration::from_secs(4);

fn hold(logind: &Proxy) -> Hold {
    let what = ("sleep", "Knead", "locking the screen", "delay");
    logind
        .call("Inhibit", &what)
        .map_err(|error| warn!("sleep will not wait for the lock: {error}"))
        .ok()
}

fn watch(to: &Sender<Hold>) -> zbus::Result<()> {
    let bus = Connection::system()?;
    let logind = Proxy::new(
        &bus,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )?;
    let changes = logind.receive_signal("PrepareForSleep")?;
    let mut held = hold(&logind);
    for change in changes {
        let sleeping: bool = change.body().deserialize()?;
        if !sleeping {
            held = hold(&logind);
        } else if to.send(held.take()).is_err() {
            break;
        }
    }
    Ok(())
}

pub fn listen(handle: &LoopHandle<'static, Knead>) {
    let (to, from) = channel();
    let added = handle.insert_source(from, |event, (), state| {
        state.watch.woke(crate::slow::Why::Sleep);
        if let Event::Msg(hold) = event {
            state.about_to_sleep(hold);
        }
    });
    if let Err(error) = added {
        warn!("sleep: {error}");
        return;
    }
    std::thread::spawn(move || {
        if let Err(error) = watch(&to) {
            warn!("the screen will not lock before sleep: {error}");
        }
    });
}

impl Knead {
    fn about_to_sleep(&mut self, hold: Hold) {
        info!("about to sleep");
        self.start_locker();
        let mut hold = Some(hold);
        let step = Duration::from_millis(50);
        let mut left = LATEST.as_millis() / step.as_millis();
        self.timer(step, move |state| {
            left -= 1;
            if state.lock_is_up() || left == 0 {
                drop(hold.take());
                return TimeoutAction::Drop;
            }
            TimeoutAction::ToDuration(step)
        });
    }
}
