//! Кадр полотна Run screen (SPEC §37 SH-10.2, SPEC §38 SC-2.5):
//! свої типи без Cap'n Proto — їх малює `mc_termview`.

use futures::channel::{mpsc, oneshot};
use mc_proto::convert;
use mc_proto::opsbox_capnp::screen_sink;

pub use mc_frame::{Frame, FrameColor, FrameCursor, FrameLine, FrameStyle};

/// Кадри полотна: кадр і сигнал «застосовано» — Opsbox шле наступний, коли
/// Pult застосував (керування потоком, SH-10.3).
pub type Frames = mpsc::UnboundedReceiver<(Frame, oneshot::Sender<()>)>;

pub(crate) struct ScreenSinkImpl(pub(crate) mpsc::UnboundedSender<(Frame, oneshot::Sender<()>)>);

fn read_color(color: mc_proto::opsbox_capnp::color::Reader) -> FrameColor {
    use mc_proto::opsbox_capnp::color::Which;
    match color.which() {
        Ok(Which::Named(index)) => FrameColor::Named(index),
        Ok(Which::Indexed(index)) => FrameColor::Indexed(index),
        Ok(Which::Rgb(Ok(rgb))) => FrameColor::Rgb(rgb.get_r(), rgb.get_g(), rgb.get_b()),
        _ => FrameColor::Default,
    }
}

impl screen_sink::Server for ScreenSinkImpl {
    async fn frame(self: capnp::capability::Rc<Self>, params: screen_sink::FrameParams, _: screen_sink::FrameResults) -> Result<(), capnp::Error> {
        let reader = params.get()?.get_frame()?;
        let mut frame = Frame {
            cols: reader.get_cols(),
            rows: reader.get_rows(),
            full: reader.get_full(),
            modes: reader.get_modes(),
            title: convert::text(reader.get_title()?).unwrap_or_default(),
            bell: reader.get_bell(),
            clipboard: reader.get_has_clipboard().then(|| reader.get_clipboard().ok().and_then(|t| convert::text(t).ok())).flatten(),
            seq: reader.get_seq(),
            ..Frame::default()
        };
        for style in reader.get_styles()?.iter() {
            frame.styles.push((
                style.get_id(),
                FrameStyle { fg: read_color(style.get_fg()?), bg: read_color(style.get_bg()?), underline: read_color(style.get_underline_color()?), flags: style.get_flags() },
            ));
        }
        for line in reader.get_lines()?.iter() {
            frame.lines.push(FrameLine {
                row: line.get_row(),
                wrap: line.get_wrap(),
                text: convert::text(line.get_text()?).unwrap_or_default(),
                runs: line.get_runs()?.iter().collect(),
                line: line.get_line(),
                offset: line.get_offset(),
            });
        }
        let cursor = reader.get_cursor()?;
        frame.cursor = FrameCursor {
            row: cursor.get_row(),
            col: cursor.get_col(),
            shape: cursor.get_shape().map_or(0, |shape| shape as u8),
            visible: cursor.get_visible(),
            blink: cursor.get_blink(),
        };
        let (applied, done) = oneshot::channel();
        if self.0.unbounded_send((frame, applied)).is_ok() {
            // Вікно закрилось, не застосувавши кадру, — кадр і так нікому.
            let _ = done.await;
        }
        Ok(())
    }
}

