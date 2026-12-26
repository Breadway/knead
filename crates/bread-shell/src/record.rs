//! Records the screen, as `bread-shell record FILE`. It is a process of its
//! own, so that its memory goes when it does. It stops when its standard input
//! closes, which also ends a recording properly if the shell crashes.

use std::{
    io::{Read, Write},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use smithay_client_toolkit::{
    delegate_output, delegate_registry, delegate_shm,
    output::{OutputHandler, OutputState},
    reexports::client::{
        Connection, Dispatch, QueueHandle, delegate_noop,
        globals::registry_queue_init,
        protocol::{wl_output, wl_shm},
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    shm::{Shm, ShmHandler, slot::SlotPool},
};
use wayland_protocols::ext::{
    image_capture_source::v1::client::{
        ext_image_capture_source_v1::ExtImageCaptureSourceV1,
        ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
    },
    image_copy_capture::v1::client::{
        ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1},
        ext_image_copy_capture_manager_v1::{ExtImageCopyCaptureManagerV1, Options},
        ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
    },
};

const EVERY: Duration = Duration::from_millis(33);
const GPU: &str = "/dev/dri/renderD128";

struct Recorder {
    registry: RegistryState,
    outputs: OutputState,
    shm: Shm,
    size: (u32, u32),
    known: bool,
    ready: bool,
    over: bool,
}

/// Whether the graphics chip can encode, which costs far less than the CPU.
fn has_encoder() -> bool {
    let mut test = Command::new("ffmpeg");
    test.args(["-v", "quiet", "-vaapi_device", GPU, "-f", "lavfi"])
        .args(["-i", "color=size=320x240:duration=0.1"])
        .args(["-vf", "format=nv12,hwupload", "-c:v", "h264_vaapi"])
        .args(["-f", "null", "-"])
        .stdin(Stdio::null());
    test.status().is_ok_and(|s| s.success())
}

fn encoder((w, h): (u32, u32), file: &str) -> Result<Child> {
    let gpu = has_encoder();
    let mut ffmpeg = Command::new("ffmpeg");
    ffmpeg.args(["-v", "error", "-y"]);
    if gpu {
        ffmpeg.args(["-vaapi_device", GPU]);
    }
    ffmpeg
        .args(["-f", "rawvideo", "-pixel_format", "bgra"])
        .args(["-use_wallclock_as_timestamps", "1"])
        .args(["-video_size", &format!("{w}x{h}"), "-i", "-"]);
    // Video needs even sizes.
    let even = "crop=trunc(iw/2)*2:trunc(ih/2)*2";
    if gpu {
        ffmpeg.args(["-vf", &format!("{even},format=nv12,hwupload")]);
        ffmpeg.args(["-c:v", "h264_vaapi", "-qp", "23"]);
    } else {
        ffmpeg.args(["-vf", &format!("{even},format=yuv420p")]);
        ffmpeg.args(["-c:v", "libx264", "-preset", "ultrafast", "-crf", "23"]);
    }
    // Written in pieces, so that a cut-off file still plays.
    ffmpeg
        .args(["-fps_mode", "vfr", "-movflags", "+frag_keyframe+empty_moov"])
        .arg(file)
        .stdin(Stdio::piped())
        .spawn()
        .context("ffmpeg could not be started")
}

pub fn run(file: &str) -> Result<()> {
    let stop = Arc::new(AtomicBool::new(false));
    let told = stop.clone();
    std::thread::spawn(move || {
        let _ = std::io::stdin().read_to_end(&mut Vec::new());
        told.store(true, Ordering::Relaxed);
    });
    let connection = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<Recorder>(&connection)?;
    let qh = queue.handle();
    let sources: ExtOutputImageCaptureSourceManagerV1 = globals.bind(&qh, 1..=1, ())?;
    let copies: ExtImageCopyCaptureManagerV1 = globals.bind(&qh, 1..=1, ())?;
    let mut state = Recorder {
        registry: RegistryState::new(&globals),
        outputs: OutputState::new(&globals, &qh),
        shm: Shm::bind(&globals, &qh)?,
        size: (0, 0),
        known: false,
        ready: false,
        over: false,
    };
    queue.roundtrip(&mut state)?;
    let output = state.outputs.outputs().next().context("no screen")?;
    let source = sources.create_source(&output, &qh, ());
    let session = copies.create_session(&source, Options::PaintCursors, &qh, ());
    while !state.known && !state.over {
        queue.blocking_dispatch(&mut state)?;
    }
    let (w, h) = state.size;
    ensure!(
        !state.over && w > 0 && h > 0,
        "the screen cannot be recorded"
    );
    let mut pool = SlotPool::new((w * h * 4) as usize, &state.shm)?;
    let (buffer, _) =
        pool.create_buffer(w as i32, h as i32, w as i32 * 4, wl_shm::Format::Xrgb8888)?;
    let mut ffmpeg = encoder((w, h), file)?;
    let mut pipe = ffmpeg.stdin.take().context("no pipe to ffmpeg")?;

    let mut record = || -> Result<()> {
        while !stop.load(Ordering::Relaxed) {
            let begun = Instant::now();
            state.ready = false;
            let frame = session.create_frame(&qh, ());
            frame.attach_buffer(buffer.wl_buffer());
            frame.damage_buffer(0, 0, w as i32, h as i32);
            frame.capture();
            while !state.ready && !state.over {
                queue.blocking_dispatch(&mut state)?;
            }
            frame.destroy();
            // The screen was locked or changed size.
            if state.over || state.size != (w, h) {
                break;
            }
            pipe.write_all(pool.canvas(&buffer).context("no picture")?)?;
            std::thread::sleep(EVERY.saturating_sub(begun.elapsed()));
        }
        Ok(())
    };
    let recorded = record();
    drop(pipe);
    ensure!(ffmpeg.wait()?.success(), "ffmpeg failed");
    recorded
}

impl Dispatch<ExtImageCopyCaptureSessionV1, ()> for Recorder {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureSessionV1,
        event: ext_image_copy_capture_session_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use ext_image_copy_capture_session_v1::Event;
        match event {
            Event::BufferSize { width, height } => state.size = (width, height),
            Event::Done => state.known = true,
            Event::Stopped => state.over = true,
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, ()> for Recorder {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureFrameV1,
        event: ext_image_copy_capture_frame_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use ext_image_copy_capture_frame_v1::Event;
        match event {
            Event::Ready => state.ready = true,
            Event::Failed { .. } => state.over = true,
            _ => {}
        }
    }
}

delegate_noop!(Recorder: ignore ExtImageCaptureSourceV1);
delegate_noop!(Recorder: ignore ExtOutputImageCaptureSourceManagerV1);
delegate_noop!(Recorder: ignore ExtImageCopyCaptureManagerV1);

impl OutputHandler for Recorder {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl ShmHandler for Recorder {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for Recorder {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState];
}

delegate_output!(Recorder);
delegate_shm!(Recorder);
delegate_registry!(Recorder);
