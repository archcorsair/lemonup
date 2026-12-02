//! Pictures in terminals that draw kitty graphics (kitty, Ghostty and terminals built on them).
//!
//! A picture is sent once, as a "virtual placement", and then shown by writing placeholder
//! characters in its cells: U+10EEEE in the picture's id as its color, with marks that say
//! which row and column of the picture each cell is. The terminal draws the picture there,
//! and anything drawn over those cells hides it again. See
//! <https://sw.kovidgoyal.net/kitty/graphics-protocol/#unicode-placeholders>.

use std::fmt::Write as _;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime};

use image::{DynamicImage, RgbaImage, imageops};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

/// A cell's size in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CellSize {
    pub(crate) width: u16,
    pub(crate) height: u16,
}

impl CellSize {
    /// The size taken when the terminal doesn't say: about the shape of a cell.
    pub(crate) const GUESS: Self = Self {
        width: 10,
        height: 20,
    };
}

/// The placeholder character every picture cell holds.
pub(crate) const PLACEHOLDER: char = '\u{10EEEE}';

/// Asks the terminal whether it draws kitty pictures, and its cell size. `None` when it
/// doesn't, or didn't answer in time. Call in raw mode, before anything else reads the
/// terminal's input.
pub(crate) fn query(env: &impl Fn(&str) -> Option<String>) -> Option<CellSize> {
    if !may_draw(env) {
        return None;
    }
    let answers = ask(QUERY)?;
    let (kitty, cell) = read_answers(&answers);
    if !kitty {
        return None;
    }
    Some(cell.or_else(cell_from_window).unwrap_or(CellSize::GUESS))
}

/// Whether the terminal may draw kitty pictures, from its environment alone: not WezTerm or
/// Konsole, which say they do but don't draw placeholders, and not Windows.
pub(crate) fn may_draw(env: &impl Fn(&str) -> Option<String>) -> bool {
    let set = |name: &str| env(name).is_some_and(|value| !value.is_empty());
    cfg!(unix) && !set("WEZTERM_EXECUTABLE") && !set("KONSOLE_VERSION")
}

/// The biggest cell LemonUp believes a terminal has, in pixels: past this an answer is wrong,
/// and a picture made for it would take far too much memory.
const MAX_CELL_PIXELS: u16 = 256;

impl CellSize {
    fn sane(self) -> Option<Self> {
        let fits = |pixels: u16| (1..=MAX_CELL_PIXELS).contains(&pixels);
        (fits(self.width) && fits(self.height)).then_some(self)
    }
}

/// Kitty's own question (does it take a 1x1 picture?), the cell size in pixels, then a status
/// report, which every terminal answers, so the answers end there.
const QUERY: &str = "\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[16t\x1b[5n";

/// Writes `query` to the terminal and reads its answers up to the status report. `None`
/// when nothing complete came back within a second.
#[cfg(unix)]
fn ask(query: &str) -> Option<Vec<u8>> {
    use std::io::{IsTerminal, Write};
    use std::os::fd::AsRawFd;

    // The answers come on the terminal, which isn't stdin here: LemonUp would read them as keys.
    // A query written anywhere but the terminal (stdout sent to a file) goes unanswered.
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return None;
    }
    let mut stdout = std::io::stdout();
    stdout.write_all(query.as_bytes()).ok()?;
    stdout.flush().ok()?;
    read_until_end(std::io::stdin().as_raw_fd(), Duration::from_secs(1))
}

/// Reads `fd` until the answers end, for at most `timeout`. Reads only what is already
/// there, so nothing is left reading once it returns: a key typed after a terminal that
/// never answered goes to LemonUp, not to a reader left behind.
#[cfg(unix)]
fn read_until_end(fd: std::os::fd::RawFd, timeout: Duration) -> Option<Vec<u8>> {
    let deadline = std::time::Instant::now() + timeout;
    let mut answers = Vec::new();
    let mut chunk = [0u8; 256];
    while !answers_end(&answers) {
        let left = deadline.checked_duration_since(std::time::Instant::now())?;
        match readable(fd, left) {
            Ok(true) => {}
            // A signal (a resize as LemonUp starts) cut the wait short: wait for the rest.
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Ok(false) | Err(_) => return None,
        }
        // SAFETY: `chunk` is a writable buffer of `chunk.len()` bytes for the whole call.
        let read = unsafe { libc::read(fd, chunk.as_mut_ptr().cast(), chunk.len()) };
        match read {
            0 => return None,
            read if read < 0 => {
                if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                    return None;
                }
            }
            read => answers.extend_from_slice(&chunk[..read.unsigned_abs()]),
        }
    }
    Some(answers)
}

/// Whether `fd` has something to read within `timeout`, or why it can't be asked (an
/// `Interrupted` error when a signal came first). `select`, because macOS's `poll` doesn't
/// work on terminals.
#[cfg(unix)]
fn readable(fd: std::os::fd::RawFd, timeout: Duration) -> std::io::Result<bool> {
    if !(0..libc::FD_SETSIZE as i32).contains(&fd) {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    // `suseconds_t` is 64 bits on Linux but 32 on macOS, so the conversion can fail there.
    #[allow(clippy::unnecessary_fallible_conversions)]
    let mut wait = libc::timeval {
        tv_sec: libc::time_t::try_from(timeout.as_secs()).unwrap_or(libc::time_t::MAX),
        tv_usec: libc::suseconds_t::try_from(timeout.subsec_micros()).unwrap_or(0),
    };
    // SAFETY: `fds` is a zeroed `fd_set` that FD_ZERO and FD_SET fill in, and `fd` is below
    // FD_SETSIZE, checked above. `select` reads and writes only `fds` and `wait`.
    unsafe {
        let mut fds: libc::fd_set = std::mem::zeroed();
        libc::FD_ZERO(&mut fds);
        libc::FD_SET(fd, &mut fds);
        let ready = libc::select(
            fd + 1,
            &mut fds,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut wait,
        );
        if ready < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(ready > 0 && libc::FD_ISSET(fd, &fds))
    }
}

/// Windows terminals don't draw kitty pictures.
#[cfg(not(unix))]
fn ask(_query: &str) -> Option<Vec<u8>> {
    None
}

/// Whether the answers reached the status report (`ESC [ 0 n`, or `ESC [ 3 n`).
fn answers_end(answers: &[u8]) -> bool {
    answers
        .windows(4)
        .any(|end| end == b"\x1b[0n" || end == b"\x1b[3n")
}

/// From the terminal's answers: whether it takes kitty pictures, and its cell size when it
/// said (`ESC [ 6 ; height ; width t`).
pub(crate) fn read_answers(answers: &[u8]) -> (bool, Option<CellSize>) {
    let text = String::from_utf8_lossy(answers);
    let kitty = text.contains("\x1b_Gi=31;OK");
    let cell = text.split("\x1b[6;").skip(1).find_map(|rest| {
        let (numbers, _) = rest.split_once('t')?;
        let (height, width) = numbers.split_once(';')?;
        let size = CellSize {
            width: width.parse().ok()?,
            height: height.parse().ok()?,
        };
        size.sane()
    });
    (kitty, cell)
}

/// The cell size from the window's size in pixels, where the terminal gives it.
fn cell_from_window() -> Option<CellSize> {
    let window = crossterm::terminal::window_size().ok()?;
    if window.columns == 0 || window.rows == 0 || window.width == 0 || window.height == 0 {
        return None;
    }
    CellSize {
        width: window.width / window.columns,
        height: window.height / window.rows,
    }
    .sane()
}

/// A picture made for an area of the screen: sent the first time it is drawn, then only its
/// placeholders.
pub(crate) struct Picture {
    /// The cells it takes, no more than the area it was made for.
    cells: (u16, u16),
    /// The color of its placeholders, which names its id, and the id's highest byte.
    id_color: String,
    id_extra: u16,
    /// The picture itself, until it is sent; then it goes, so memory keeps only placeholders.
    send: Mutex<Option<String>>,
}

impl Picture {
    /// `image` scaled to fit `area` cells (width, height), keeping its shape.
    pub(crate) fn new(image: &DynamicImage, area: (u16, u16), cell: CellSize) -> Self {
        let (cells, pixels) = fit(image, area, cell);
        let id = next_id();
        let [id_extra, red, green, blue] = id.to_be_bytes();
        Self {
            cells,
            id_color: format!("\x1b[38;2;{red};{green};{blue}m"),
            id_extra: u16::from(id_extra),
            send: Mutex::new(Some(send_text(&pixels, cells, id))),
        }
    }

    pub(crate) fn cells(&self) -> (u16, u16) {
        self.cells
    }

    /// Draws the picture's placeholders at the top left of `area`, with the picture itself
    /// the first time. Each row goes in its first cell, and the row's other cells are skipped.
    pub(crate) fn render(&self, area: Rect, buffer: &mut Buffer) {
        let width = area.width.min(self.cells.0);
        let height = area.height.min(self.cells.1).min(DIACRITICS.len() as u16);
        if width == 0 || height == 0 {
            return;
        }
        let mut send = self
            .send
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let rest_of_row: String =
            std::iter::repeat_n(PLACEHOLDER, usize::from(width - 1)).collect();
        // Back to where the row started (`ESC 8`, which every terminal restores the colors
        // with, so the id's color ends with the row), then just past the row, where the
        // cursor would be had each placeholder taken one cell: a cell drawn next without a
        // move lands in its place.
        let back = format!("\x1b8\x1b[{width}C");
        for y in 0..height {
            let mut symbol = String::new();
            if let Some(send) = send.take() {
                symbol.push_str(&send);
            }
            let _ = write!(
                symbol,
                "\x1b7{}{PLACEHOLDER}{}{}{}",
                self.id_color,
                diacritic(y),
                diacritic(0),
                diacritic(self.id_extra)
            );
            symbol.push_str(&rest_of_row);
            symbol.push_str(&back);
            for x in 1..width {
                if let Some(cell) = buffer.cell_mut((area.x + x, area.y + y)) {
                    cell.set_skip(true);
                }
            }
            if let Some(cell) = buffer.cell_mut((area.x, area.y + y)) {
                cell.set_symbol(&symbol);
            }
        }
    }
}

/// The cells `image` takes when scaled to fit `area` cells, and its pixels for exactly those
/// cells: the scaled picture in the middle of a clear background.
fn fit(image: &DynamicImage, area: (u16, u16), cell: CellSize) -> ((u16, u16), RgbaImage) {
    let (cell_width, cell_height) = (u32::from(cell.width.max(1)), u32::from(cell.height.max(1)));
    let room = (
        u32::from(area.0) * cell_width,
        u32::from(area.1) * cell_height,
    );
    let scaled = image.resize(room.0.max(1), room.1.max(1), imageops::FilterType::Triangle);
    // At least two columns where the area has them: the cell after a one-column picture
    // would be left out of ratatui's next diff (the first cell's text reads as wide), and
    // keep what was drawn there before.
    let cells = (
        scaled
            .width()
            .div_ceil(cell_width)
            .clamp(u32::from(area.0.clamp(1, 2)), u32::from(area.0.max(1))),
        scaled
            .height()
            .div_ceil(cell_height)
            .clamp(1, u32::from(area.1.max(1))),
    );
    let mut pixels = RgbaImage::new(cells.0 * cell_width, cells.1 * cell_height);
    let x = (pixels.width().saturating_sub(scaled.width())) / 2;
    let y = (pixels.height().saturating_sub(scaled.height())) / 2;
    imageops::overlay(&mut pixels, &scaled.to_rgba8(), i64::from(x), i64::from(y));
    let cells = (
        u16::try_from(cells.0).unwrap_or(u16::MAX),
        u16::try_from(cells.1).unwrap_or(u16::MAX),
    );
    (cells, pixels)
}

/// A new picture id. Ids start at a value of this run's own, so pictures of two LemonUps in
/// one terminal don't share one, and never take the value 0.
fn next_id() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let _ = NEXT.compare_exchange(0, seed(), Ordering::SeqCst, Ordering::SeqCst);
    loop {
        let id = NEXT.fetch_add(0x9E37_79B9, Ordering::SeqCst);
        if id != 0 {
            return id;
        }
    }
}

fn seed() -> u32 {
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| since.subsec_nanos());
    (nanos ^ std::process::id().rotate_left(16)) | 1
}

/// The text that sends `pixels` (RGBA) as picture `id` for placeholders, in pieces of at most
/// 4096 base64 characters, with the terminal's replies turned off.
fn send_text(pixels: &RgbaImage, cells: (u16, u16), id: u32) -> String {
    const PIECE: usize = 4096 / 4 * 3;
    let bytes = pixels.as_raw();
    let pieces = bytes.chunks(PIECE).count();
    let mut text = String::with_capacity(bytes.len() / 3 * 4 + pieces * 64);
    for (index, piece) in bytes.chunks(PIECE).enumerate() {
        text.push_str("\x1b_Gq=2,");
        if index == 0 {
            let _ = write!(
                text,
                "i={id},a=T,U=1,f=32,t=d,s={},v={},c={},r={},",
                pixels.width(),
                pixels.height(),
                cells.0,
                cells.1
            );
        }
        let more = u8::from(index + 1 < pieces);
        let _ = write!(text, "m={more};");
        base64(piece, &mut text);
        text.push_str("\x1b\\");
    }
    text
}

/// Standard base64 with padding.
fn base64(bytes: &[u8], out: &mut String) {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    for group in bytes.chunks(3) {
        let value = (u32::from(group[0]) << 16)
            | (u32::from(*group.get(1).unwrap_or(&0)) << 8)
            | u32::from(*group.get(2).unwrap_or(&0));
        for (index, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            if index <= group.len() {
                out.push(char::from(ALPHABET[((value >> shift) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
}

fn diacritic(index: u16) -> char {
    DIACRITICS
        .get(usize::from(index))
        .copied()
        .unwrap_or(DIACRITICS[0])
}

/// The marks that number a placeholder's row, column and id byte, in kitty's order
/// (<https://sw.kovidgoyal.net/kitty/_downloads/f0a0de9ec8d9ff4456206db8e0814937/rowcolumn-diacritics.txt>).
static DIACRITICS: [char; 297] = [
    '\u{305}',
    '\u{30D}',
    '\u{30E}',
    '\u{310}',
    '\u{312}',
    '\u{33D}',
    '\u{33E}',
    '\u{33F}',
    '\u{346}',
    '\u{34A}',
    '\u{34B}',
    '\u{34C}',
    '\u{350}',
    '\u{351}',
    '\u{352}',
    '\u{357}',
    '\u{35B}',
    '\u{363}',
    '\u{364}',
    '\u{365}',
    '\u{366}',
    '\u{367}',
    '\u{368}',
    '\u{369}',
    '\u{36A}',
    '\u{36B}',
    '\u{36C}',
    '\u{36D}',
    '\u{36E}',
    '\u{36F}',
    '\u{483}',
    '\u{484}',
    '\u{485}',
    '\u{486}',
    '\u{487}',
    '\u{592}',
    '\u{593}',
    '\u{594}',
    '\u{595}',
    '\u{597}',
    '\u{598}',
    '\u{599}',
    '\u{59C}',
    '\u{59D}',
    '\u{59E}',
    '\u{59F}',
    '\u{5A0}',
    '\u{5A1}',
    '\u{5A8}',
    '\u{5A9}',
    '\u{5AB}',
    '\u{5AC}',
    '\u{5AF}',
    '\u{5C4}',
    '\u{610}',
    '\u{611}',
    '\u{612}',
    '\u{613}',
    '\u{614}',
    '\u{615}',
    '\u{616}',
    '\u{617}',
    '\u{657}',
    '\u{658}',
    '\u{659}',
    '\u{65A}',
    '\u{65B}',
    '\u{65D}',
    '\u{65E}',
    '\u{6D6}',
    '\u{6D7}',
    '\u{6D8}',
    '\u{6D9}',
    '\u{6DA}',
    '\u{6DB}',
    '\u{6DC}',
    '\u{6DF}',
    '\u{6E0}',
    '\u{6E1}',
    '\u{6E2}',
    '\u{6E4}',
    '\u{6E7}',
    '\u{6E8}',
    '\u{6EB}',
    '\u{6EC}',
    '\u{730}',
    '\u{732}',
    '\u{733}',
    '\u{735}',
    '\u{736}',
    '\u{73A}',
    '\u{73D}',
    '\u{73F}',
    '\u{740}',
    '\u{741}',
    '\u{743}',
    '\u{745}',
    '\u{747}',
    '\u{749}',
    '\u{74A}',
    '\u{7EB}',
    '\u{7EC}',
    '\u{7ED}',
    '\u{7EE}',
    '\u{7EF}',
    '\u{7F0}',
    '\u{7F1}',
    '\u{7F3}',
    '\u{816}',
    '\u{817}',
    '\u{818}',
    '\u{819}',
    '\u{81B}',
    '\u{81C}',
    '\u{81D}',
    '\u{81E}',
    '\u{81F}',
    '\u{820}',
    '\u{821}',
    '\u{822}',
    '\u{823}',
    '\u{825}',
    '\u{826}',
    '\u{827}',
    '\u{829}',
    '\u{82A}',
    '\u{82B}',
    '\u{82C}',
    '\u{82D}',
    '\u{951}',
    '\u{953}',
    '\u{954}',
    '\u{F82}',
    '\u{F83}',
    '\u{F86}',
    '\u{F87}',
    '\u{135D}',
    '\u{135E}',
    '\u{135F}',
    '\u{17DD}',
    '\u{193A}',
    '\u{1A17}',
    '\u{1A75}',
    '\u{1A76}',
    '\u{1A77}',
    '\u{1A78}',
    '\u{1A79}',
    '\u{1A7A}',
    '\u{1A7B}',
    '\u{1A7C}',
    '\u{1B6B}',
    '\u{1B6D}',
    '\u{1B6E}',
    '\u{1B6F}',
    '\u{1B70}',
    '\u{1B71}',
    '\u{1B72}',
    '\u{1B73}',
    '\u{1CD0}',
    '\u{1CD1}',
    '\u{1CD2}',
    '\u{1CDA}',
    '\u{1CDB}',
    '\u{1CE0}',
    '\u{1DC0}',
    '\u{1DC1}',
    '\u{1DC3}',
    '\u{1DC4}',
    '\u{1DC5}',
    '\u{1DC6}',
    '\u{1DC7}',
    '\u{1DC8}',
    '\u{1DC9}',
    '\u{1DCB}',
    '\u{1DCC}',
    '\u{1DD1}',
    '\u{1DD2}',
    '\u{1DD3}',
    '\u{1DD4}',
    '\u{1DD5}',
    '\u{1DD6}',
    '\u{1DD7}',
    '\u{1DD8}',
    '\u{1DD9}',
    '\u{1DDA}',
    '\u{1DDB}',
    '\u{1DDC}',
    '\u{1DDD}',
    '\u{1DDE}',
    '\u{1DDF}',
    '\u{1DE0}',
    '\u{1DE1}',
    '\u{1DE2}',
    '\u{1DE3}',
    '\u{1DE4}',
    '\u{1DE5}',
    '\u{1DE6}',
    '\u{1DFE}',
    '\u{20D0}',
    '\u{20D1}',
    '\u{20D4}',
    '\u{20D5}',
    '\u{20D6}',
    '\u{20D7}',
    '\u{20DB}',
    '\u{20DC}',
    '\u{20E1}',
    '\u{20E7}',
    '\u{20E9}',
    '\u{20F0}',
    '\u{2CEF}',
    '\u{2CF0}',
    '\u{2CF1}',
    '\u{2DE0}',
    '\u{2DE1}',
    '\u{2DE2}',
    '\u{2DE3}',
    '\u{2DE4}',
    '\u{2DE5}',
    '\u{2DE6}',
    '\u{2DE7}',
    '\u{2DE8}',
    '\u{2DE9}',
    '\u{2DEA}',
    '\u{2DEB}',
    '\u{2DEC}',
    '\u{2DED}',
    '\u{2DEE}',
    '\u{2DEF}',
    '\u{2DF0}',
    '\u{2DF1}',
    '\u{2DF2}',
    '\u{2DF3}',
    '\u{2DF4}',
    '\u{2DF5}',
    '\u{2DF6}',
    '\u{2DF7}',
    '\u{2DF8}',
    '\u{2DF9}',
    '\u{2DFA}',
    '\u{2DFB}',
    '\u{2DFC}',
    '\u{2DFD}',
    '\u{2DFE}',
    '\u{2DFF}',
    '\u{A66F}',
    '\u{A67C}',
    '\u{A67D}',
    '\u{A6F0}',
    '\u{A6F1}',
    '\u{A8E0}',
    '\u{A8E1}',
    '\u{A8E2}',
    '\u{A8E3}',
    '\u{A8E4}',
    '\u{A8E5}',
    '\u{A8E6}',
    '\u{A8E7}',
    '\u{A8E8}',
    '\u{A8E9}',
    '\u{A8EA}',
    '\u{A8EB}',
    '\u{A8EC}',
    '\u{A8ED}',
    '\u{A8EE}',
    '\u{A8EF}',
    '\u{A8F0}',
    '\u{A8F1}',
    '\u{AAB0}',
    '\u{AAB2}',
    '\u{AAB3}',
    '\u{AAB7}',
    '\u{AAB8}',
    '\u{AABE}',
    '\u{AABF}',
    '\u{AAC1}',
    '\u{FE20}',
    '\u{FE21}',
    '\u{FE22}',
    '\u{FE23}',
    '\u{FE24}',
    '\u{FE25}',
    '\u{FE26}',
    '\u{10A0F}',
    '\u{10A38}',
    '\u{1D185}',
    '\u{1D186}',
    '\u{1D187}',
    '\u{1D188}',
    '\u{1D189}',
    '\u{1D1AA}',
    '\u{1D1AB}',
    '\u{1D1AC}',
    '\u{1D1AD}',
    '\u{1D242}',
    '\u{1D243}',
    '\u{1D244}',
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_the_standard_alphabet_and_padding() {
        for (bytes, expected) in [
            (&b""[..], ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foobar", "Zm9vYmFy"),
            (&[0xff, 0xfe, 0x00][..], "//4A"),
        ] {
            let mut out = String::new();
            base64(bytes, &mut out);
            assert_eq!(out, expected);
        }
    }

    #[test]
    fn the_answers_say_kitty_and_the_cell_size() {
        let ghostty = b"\x1b_Gi=31;OK\x1b\\\x1b[6;36;17t\x1b[0n";
        assert_eq!(
            read_answers(ghostty),
            (
                true,
                Some(CellSize {
                    width: 17,
                    height: 36
                })
            )
        );
        assert!(answers_end(ghostty));
        // A terminal without kitty pictures answers only the status report.
        let plain = b"\x1b[0n";
        assert_eq!(read_answers(plain), (false, None));
        assert!(answers_end(plain));
        assert!(!answers_end(b"\x1b_Gi=31;OK\x1b\\"));
        // A cell size no terminal has is no answer.
        let wrong = b"\x1b_Gi=31;OK\x1b\\\x1b[6;65535;65535t\x1b[0n";
        assert_eq!(read_answers(wrong), (true, None));
    }

    #[test]
    fn terminals_that_draw_no_placeholders_are_not_asked() {
        let wezterm =
            |name: &str| (name == "WEZTERM_EXECUTABLE").then(|| "/usr/bin/wezterm".to_string());
        assert!(!may_draw(&wezterm));
        assert_eq!(query(&wezterm), None);
        let konsole = |name: &str| (name == "KONSOLE_VERSION").then(|| "230804".to_string());
        assert!(!may_draw(&konsole));
        assert_eq!(query(&konsole), None);
        assert_eq!(may_draw(&|_: &str| None), cfg!(unix));
    }

    /// A signal while LemonUp waits for the answers (a resize as it starts) doesn't end the
    /// wait: the answers that come after it are still read.
    #[cfg(unix)]
    #[test]
    fn a_signal_during_the_wait_still_reads_the_answers() {
        use std::io::Write;
        use std::os::fd::AsRawFd;
        use std::sync::atomic::AtomicBool;

        static CAUGHT: AtomicBool = AtomicBool::new(false);
        extern "C" fn caught(_: libc::c_int) {
            CAUGHT.store(true, Ordering::SeqCst);
        }
        /// Puts back the signal's action from before the test, even when it fails.
        struct PutBack(libc::sigaction);
        impl Drop for PutBack {
            fn drop(&mut self) {
                // SAFETY: the action saved before the test changed it.
                unsafe { libc::sigaction(libc::SIGUSR2, &self.0, std::ptr::null_mut()) };
            }
        }

        CAUGHT.store(false, Ordering::SeqCst);
        // SAFETY: a handler that only sets a flag, for a signal nothing else in the tests
        // uses, installed without SA_RESTART so `select` returns early with EINTR.
        let _put_back = PutBack(unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = caught as extern "C" fn(libc::c_int) as libc::sighandler_t;
            libc::sigemptyset(&mut action.sa_mask);
            action.sa_flags = 0;
            let mut before: libc::sigaction = std::mem::zeroed();
            assert_eq!(libc::sigaction(libc::SIGUSR2, &action, &mut before), 0);
            before
        });
        let (reader, mut writer) = std::io::pipe().expect("pipe");
        // SAFETY: pthread_self names this thread; the scope below joins the helper before
        // this thread can end, even if the read panics.
        let waiting = unsafe { libc::pthread_self() };
        let answers = std::thread::scope(|scope| {
            scope.spawn(move || {
                std::thread::sleep(Duration::from_millis(100));
                // SAFETY: `waiting` is the test's thread, alive until the scope ends.
                assert_eq!(unsafe { libc::pthread_kill(waiting, libc::SIGUSR2) }, 0);
                std::thread::sleep(Duration::from_millis(100));
                writer
                    .write_all(b"\x1b_Gi=31;OK\x1b\\\x1b[6;20;10t\x1b[0n")
                    .expect("write");
            });
            read_until_end(reader.as_raw_fd(), Duration::from_secs(2))
        });
        assert!(CAUGHT.load(Ordering::SeqCst), "the signal came");
        let answers = answers.expect("answers after the signal");
        assert!(read_answers(&answers).0);
    }

    #[cfg(unix)]
    #[test]
    fn a_terminal_that_doesnt_answer_leaves_nothing_reading_its_input() {
        use std::io::{Read, Write};
        use std::os::fd::AsRawFd;

        let (mut reader, mut writer) = std::io::pipe().expect("pipe");
        let started = std::time::Instant::now();
        assert_eq!(
            read_until_end(reader.as_raw_fd(), Duration::from_millis(50)),
            None
        );
        assert!(started.elapsed() < Duration::from_secs(1));
        // A key typed afterwards is still there for LemonUp.
        writer.write_all(b"j").expect("write");
        let mut key = [0u8; 1];
        reader.read_exact(&mut key).expect("read");
        assert_eq!(&key, b"j");
        // A terminal that answers: read up to its status report.
        writer
            .write_all(b"\x1b_Gi=31;OK\x1b\\\x1b[6;20;10t\x1b[0n")
            .expect("write");
        let answers = read_until_end(reader.as_raw_fd(), Duration::from_secs(1)).expect("answers");
        assert_eq!(
            read_answers(&answers),
            (
                true,
                Some(CellSize {
                    width: 10,
                    height: 20
                })
            )
        );
    }

    #[test]
    fn a_picture_fits_its_area_keeping_its_shape() {
        let cell = CellSize {
            width: 10,
            height: 20,
        };
        // A wide picture in a 14x6 area: as wide as the area, fewer rows.
        let wide = DynamicImage::new_rgba8(400, 100);
        let picture = Picture::new(&wide, (14, 6), cell);
        assert_eq!(picture.cells(), (14, 2));
        // A square one: as tall as the area.
        let square = DynamicImage::new_rgba8(64, 64);
        let picture = Picture::new(&square, (14, 6), cell);
        assert_eq!(picture.cells(), (12, 6));
        let send = picture
            .send
            .lock()
            .expect("send")
            .clone()
            .expect("not sent yet");
        assert!(send.contains("s=120,v=120,"), "{}", &send[..80]);
        // A tall one in a row's two cells still takes both, so nothing old shows beside it.
        let tall = DynamicImage::new_rgba8(20, 100);
        let picture = Picture::new(&tall, (2, 1), cell);
        assert_eq!(picture.cells(), (2, 1));
    }

    #[test]
    fn a_picture_is_sent_once_then_only_its_placeholders() {
        let picture = Picture::new(
            &DynamicImage::new_rgba8(16, 16),
            (2, 1),
            CellSize {
                width: 8,
                height: 16,
            },
        );
        let draw = || {
            let mut buffer = Buffer::empty(Rect::new(0, 0, 4, 2));
            picture.render(Rect::new(1, 0, 2, 1), &mut buffer);
            (buffer[(1, 0)].symbol().to_string(), buffer[(2, 0)].skip)
        };
        let (first, skipped) = draw();
        assert!(first.starts_with("\x1b_Gq=2,i="), "{first:?}");
        assert!(first.contains(",a=T,U=1,f=32,t=d,s=16,v=16,c=2,r=1,m=0;"));
        // One row: back to its start (colors too), then just past its two cells.
        assert!(first.contains("\x1b7\x1b[38;2;"), "{first:?}");
        assert!(first.ends_with("\x1b8\x1b[2C"), "{first:?}");
        assert!(first.contains(PLACEHOLDER));
        assert!(skipped);
        let (second, _) = draw();
        assert!(!second.contains("\x1b_G") && second.contains(PLACEHOLDER));
        // Once sent, the picture itself is no longer kept.
        assert!(picture.send.lock().expect("send").is_none());
    }

    #[test]
    fn each_row_of_a_picture_ends_just_past_itself_on_its_own_row() {
        let picture = Picture::new(
            &DynamicImage::new_rgba8(16, 48),
            (1, 3),
            CellSize {
                width: 16,
                height: 16,
            },
        );
        assert_eq!(picture.cells(), (1, 3));
        let mut buffer = Buffer::empty(Rect::new(0, 0, 4, 3));
        picture.render(Rect::new(0, 0, 1, 3), &mut buffer);
        for y in 0..3 {
            let row = buffer[(0, y)].symbol();
            // A cell drawn next without a move, the one after the picture, lands in place:
            // never on a row below or over the picture.
            assert!(row.ends_with("\x1b8\x1b[1C"), "{row:?}");
            let after = row.rsplit(PLACEHOLDER).next().unwrap_or_default();
            assert!(!after.contains('B'), "{after:?}");
        }
    }

    #[test]
    fn text_after_a_picture_still_changes_on_later_frames() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        // A tall, narrow picture, which alone would take one column of the row's two.
        let picture = Picture::new(
            &DynamicImage::new_rgba8(2, 100),
            (2, 1),
            CellSize {
                width: 8,
                height: 16,
            },
        );
        // Text right after the picture's cells: ratatui reads the first cell's text as wide
        // and leaves the next cell out of its diff, so that cell must be the picture's own.
        let after = picture.cells().0;
        let mut terminal = Terminal::new(TestBackend::new(20, 1)).expect("terminal");
        // The first frame sends the picture: its first cell's text is thousands of characters.
        for name in ["First name", "Other name", "Third"] {
            terminal
                .draw(|frame| {
                    let buffer = frame.buffer_mut();
                    picture.render(Rect::new(0, 0, 2, 1), buffer);
                    buffer.set_string(after, 0, name, ratatui::style::Style::default());
                })
                .expect("draw");
            let shown: String = (after..20)
                .map(|x| terminal.backend().buffer()[(x, 0)].symbol().to_string())
                .collect();
            assert_eq!(shown.trim_end(), name);
        }
    }

    #[test]
    fn ids_are_never_zero_and_differ() {
        let first = next_id();
        let second = next_id();
        assert_ne!(first, 0);
        assert_ne!(first, second);
    }
}
