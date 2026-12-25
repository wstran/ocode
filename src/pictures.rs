//! Pictures inside a document. The terminal is sent each one once, under a
//! number; on the page stand placeholder characters that name the picture and
//! the piece of it each cell shows (kitty's Unicode placeholders). So pictures
//! scroll, are cut off at the edge and go away like any other text.

use std::collections::HashMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use image::imageops::FilterType;
use image::{ImageFormat, ImageReader};
use ratatui::style::Color;

use crate::media;

const PLACEHOLDER: char = '\u{10eeee}';

/// Pictures are numbered from here, out of the way of what other programs show.
const FIRST_ID: u32 = 0x0c_0d_00;

/// Pixels of a picture to a row of text: the height of a line on GitHub, so a
/// picture takes the room beside the text its author saw it take.
const ROW_PIXELS: f64 = 24.0;

/// Lower pictures stay a line of text: they are icons and badges.
const LEAST_ROWS: f64 = 2.5;

/// Cell size assumed where the terminal does not say.
const CELL: (u16, u16) = (20, 40);

/// The marks that number the rows and columns of a picture: the first of those
/// kitty lists in `rowcolumn-diacritics.txt`, in its order.
const MARKS: [char; 160] = [
    '\u{305}', '\u{30d}', '\u{30e}', '\u{310}', '\u{312}', '\u{33d}', '\u{33e}', '\u{33f}',
    '\u{346}', '\u{34a}', '\u{34b}', '\u{34c}', '\u{350}', '\u{351}', '\u{352}', '\u{357}',
    '\u{35b}', '\u{363}', '\u{364}', '\u{365}', '\u{366}', '\u{367}', '\u{368}', '\u{369}',
    '\u{36a}', '\u{36b}', '\u{36c}', '\u{36d}', '\u{36e}', '\u{36f}', '\u{483}', '\u{484}',
    '\u{485}', '\u{486}', '\u{487}', '\u{592}', '\u{593}', '\u{594}', '\u{595}', '\u{597}',
    '\u{598}', '\u{599}', '\u{59c}', '\u{59d}', '\u{59e}', '\u{59f}', '\u{5a0}', '\u{5a1}',
    '\u{5a8}', '\u{5a9}', '\u{5ab}', '\u{5ac}', '\u{5af}', '\u{5c4}', '\u{610}', '\u{611}',
    '\u{612}', '\u{613}', '\u{614}', '\u{615}', '\u{616}', '\u{617}', '\u{657}', '\u{658}',
    '\u{659}', '\u{65a}', '\u{65b}', '\u{65d}', '\u{65e}', '\u{6d6}', '\u{6d7}', '\u{6d8}',
    '\u{6d9}', '\u{6da}', '\u{6db}', '\u{6dc}', '\u{6df}', '\u{6e0}', '\u{6e1}', '\u{6e2}',
    '\u{6e4}', '\u{6e7}', '\u{6e8}', '\u{6eb}', '\u{6ec}', '\u{730}', '\u{732}', '\u{733}',
    '\u{735}', '\u{736}', '\u{73a}', '\u{73d}', '\u{73f}', '\u{740}', '\u{741}', '\u{743}',
    '\u{745}', '\u{747}', '\u{749}', '\u{74a}', '\u{7eb}', '\u{7ec}', '\u{7ed}', '\u{7ee}',
    '\u{7ef}', '\u{7f0}', '\u{7f1}', '\u{7f3}', '\u{816}', '\u{817}', '\u{818}', '\u{819}',
    '\u{81b}', '\u{81c}', '\u{81d}', '\u{81e}', '\u{81f}', '\u{820}', '\u{821}', '\u{822}',
    '\u{823}', '\u{825}', '\u{826}', '\u{827}', '\u{829}', '\u{82a}', '\u{82b}', '\u{82c}',
    '\u{82d}', '\u{951}', '\u{953}', '\u{954}', '\u{f82}', '\u{f83}', '\u{f86}', '\u{f87}',
    '\u{135d}', '\u{135e}', '\u{135f}', '\u{17dd}', '\u{193a}', '\u{1a17}', '\u{1a75}', '\u{1a76}',
    '\u{1a77}', '\u{1a78}', '\u{1a79}', '\u{1a7a}', '\u{1a7b}', '\u{1a7c}', '\u{1b6b}', '\u{1b6d}',
    '\u{1b6e}', '\u{1b6f}', '\u{1b70}', '\u{1b71}', '\u{1b72}', '\u{1b73}', '\u{1cd0}', '\u{1cd1}',
];

/// A picture's place on the page: its number, and the cells it covers.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Frame {
    pub id: u32,

    pub cols: u16,

    pub rows: u16,
}

impl Frame {
    /// The colour that carries the picture's number to the terminal.
    pub fn colour(self) -> Color {
        Color::Rgb((self.id >> 16) as u8, (self.id >> 8) as u8, self.id as u8)
    }

    /// The characters that stand for one row of the picture.
    pub fn row(self, row: u16) -> String {
        (0..self.cols).flat_map(|col| [PLACEHOLDER, MARKS[row as usize], MARKS[col as usize]]).collect()
    }
}

/// A file at one size. The same file at another size is another picture, sent
/// with the pixels that one needs.
struct Picture {
    frame: Frame,

    path: PathBuf,

    /// Whether the page as it was last laid out has it.
    placed: bool,

    /// Whether the page on screen is waiting for it.
    wanted: bool,

    sent: bool,
}

/// The pictures of the open document.
pub struct Pictures {
    on: bool,

    /// A cell in pixels.
    cell: (u16, u16),

    /// The size of every file asked for, in pixels; `None` for one that turned
    /// out not to be a picture.
    sizes: HashMap<PathBuf, Option<(u32, u32)>>,

    pictures: Vec<Picture>,

    next_id: u32,

    /// Deletions still to be told to the terminal.
    outbox: Vec<u8>,

    /// Goes up when pages laid out before are out of date.
    pub generation: u32,
}

/// Whether the terminal is known to place pictures by placeholder characters,
/// unless the config says (`pictures = on` or `off`). Inside tmux they would
/// need an envelope of their own, and without colours they lose their number,
/// so none are drawn there.
pub fn wanted() -> bool {
    let is = |name: &str, value: &str| std::env::var(name).is_ok_and(|v| v == value);

    let set = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());

    match crate::config::setting("pictures").as_deref() {
        Some("on") => true,

        Some("off") => false,

        _ => !set("TMUX") && !set("NO_COLOR") && (is("TERM_PROGRAM", "ghostty") || is("TERM", "xterm-kitty")),
    }
}

impl Pictures {
    pub fn new(on: bool) -> Self {
        Self {
            on,
            cell: CELL,
            sizes: HashMap::new(),
            pictures: Vec::new(),
            next_id: FIRST_ID,
            outbox: Vec::new(),
            generation: 0,
        }
    }

    pub fn on(&self) -> bool {
        self.on
    }

    /// Take the size of a cell from that of the whole screen, which some
    /// terminals leave at zero.
    pub fn measure_cell(&mut self, pixels: (u16, u16), cells: (u16, u16)) {
        let cell = (pixels.0.checked_div(cells.0).unwrap_or(0), pixels.1.checked_div(cells.1).unwrap_or(0));

        if cell.0 > 0 && cell.1 > 0 && cell != self.cell {
            self.cell = cell;

            self.generation += 1;

            // Sent with the pixels the old cells had, they would be blurred.
            self.drop_all_but(|_| false);
        }
    }

    /// The place for the picture in `path` within `room` cells, or `None` when
    /// it cannot be drawn or is too small to be more than an icon. `width` is
    /// what the document asks for: pixels, or a share of the page.
    pub fn frame(&mut self, path: &Path, width: Option<&str>, room: (u16, u16)) -> Option<Frame> {
        if !self.on {
            return None;
        }

        let size = *self.sizes.entry(path.to_path_buf()).or_insert_with(|| {
            ImageReader::open(path).ok()?.with_guessed_format().ok()?.into_dimensions().ok()
        });

        let (cols, rows) = self.fit(size?, width, room)?;

        let known = self.pictures.iter_mut().find(|p| p.path == path && (p.frame.cols, p.frame.rows) == (cols, rows));

        if let Some(picture) = known {
            picture.placed = true;

            return Some(picture.frame);
        }

        let frame = Frame { id: self.next_id, cols, rows };

        self.next_id += 1;

        self.pictures.push(Picture { frame, path: path.to_path_buf(), placed: true, wanted: false, sent: false });

        Some(frame)
    }

    /// A page is about to be laid out: which pictures it has is yet to be seen.
    pub fn begin_page(&mut self) {
        for picture in &mut self.pictures {
            picture.placed = false;
        }
    }

    /// The page is laid out: drop what it no longer has, such as the size a
    /// picture had before the window was made wider.
    pub fn end_page(&mut self) {
        self.drop_all_but(|picture| picture.placed);
    }

    fn drop_all_but(&mut self, kept: impl Fn(&Picture) -> bool) {
        for picture in self.pictures.iter().filter(|p| p.sent && !kept(p)) {
            self.outbox.extend(format!("\x1b_Ga=d,d=I,i={},q=2\x1b\\", picture.frame.id).into_bytes());
        }

        self.pictures.retain(kept);
    }

    fn fit(&self, (width, height): (u32, u32), asked: Option<&str>, (cols, rows): (u16, u16)) -> Option<(u16, u16)> {
        let limit = MARKS.len() as u16;

        let (cols, rows) = (f64::from(cols.min(limit)), f64::from(rows.min(limit)));

        if width == 0 || height == 0 || cols < 1.0 || rows < 1.0 {
            return None;
        }

        let (cell_width, cell_height) = (f64::from(self.cell.0), f64::from(self.cell.1));

        let ratio = f64::from(height) / f64::from(width);

        let to_cols = |pixels: f64| pixels / ROW_PIXELS * cell_height / cell_width;

        let natural = match asked.map(str::trim) {
            Some(share) if share.ends_with('%') => share.trim_end_matches('%').parse().ok().map(|p: f64| cols * p / 100.0),

            Some(pixels) => pixels.trim_end_matches("px").parse().ok().map(to_cols),

            None => None,
        };

        let wide = natural.filter(|w| w.is_finite() && *w > 0.0).unwrap_or_else(|| to_cols(f64::from(width)));

        let high = |wide: f64| wide * cell_width * ratio / cell_height;

        if high(wide) < LEAST_ROWS {
            return None;
        }

        let wide = wide.min(cols).min(rows / high(1.0));

        Some((wide.round().clamp(1.0, cols) as u16, high(wide).round().clamp(1.0, rows) as u16))
    }

    /// Whether the terminal has the picture. If not, it is asked for, and
    /// [`Pictures::send`] will bring it.
    pub fn ready(&mut self, frame: Frame) -> bool {
        let Some(picture) = self.pictures.iter_mut().find(|p| p.frame == frame) else {
            return false;
        };

        picture.wanted = !picture.sent;

        picture.sent
    }

    /// What the terminal has yet to be told: pictures to drop, then those the
    /// page on screen is waiting for.
    pub fn send(&mut self) -> Vec<u8> {
        let mut out = std::mem::take(&mut self.outbox);

        for picture in self.pictures.iter_mut().filter(|p| p.wanted) {
            picture.wanted = false;

            let Frame { id, cols, rows } = picture.frame;

            let most = (u32::from(cols) * u32::from(self.cell.0), u32::from(rows) * u32::from(self.cell.1));

            match encode(&picture.path, most) {
                Some(png) => {
                    out.extend(media::transmit(&format!("a=T,U=1,f=100,i={id},p=1,c={cols},r={rows},q=2"), &png));

                    picture.sent = true;
                }

                None => {
                    self.sizes.insert(picture.path.clone(), None);

                    self.generation += 1;
                }
            }
        }

        out
    }

    /// Drop every picture, here and in the terminal: the document is closed.
    pub fn forget(&mut self) {
        self.drop_all_but(|_| false);

        self.sizes.clear();
    }
}

/// The picture as a PNG with no more pixels than it will be drawn with.
fn encode(path: &Path, most: (u32, u32)) -> Option<Vec<u8>> {
    let picture = ImageReader::open(path).ok()?.with_guessed_format().ok()?.decode().ok()?;

    let picture = if picture.width() > most.0 || picture.height() > most.1 {
        picture.resize(most.0.max(1), most.1.max(1), FilterType::Triangle)
    } else {
        picture
    };

    let mut png = Vec::new();

    picture.write_to(&mut Cursor::new(&mut png), ImageFormat::Png).ok()?;

    Some(png)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(name: &str, width: u32, height: u32) -> PathBuf {
        let path = std::env::temp_dir().join(format!("ocode_picture_{name}.png"));

        image::RgbImage::from_pixel(width, height, image::Rgb([138, 247, 218])).save(&path).unwrap();

        path
    }

    #[test]
    fn a_picture_keeps_its_shape_and_stays_in_its_room() {
        let mut pictures = Pictures::new(true);

        // Cells twice as high as they are wide.
        pictures.measure_cell((2000, 1000), (100, 25));

        let path = picture("shape", 480, 240);

        let mut place = |width: Option<&str>, room| pictures.frame(&path, width, room).map(|f| (f.cols, f.rows));

        assert_eq!(place(None, (96, 40)), Some((40, 10)), "24 pixels to a row");

        assert_eq!(place(None, (20, 40)), Some((20, 5)), "as wide as there is room");

        assert_eq!(place(None, (96, 6)), Some((24, 6)), "or as high");

        assert_eq!(place(Some("240"), (96, 40)), Some((20, 5)), "the document may ask for a width");

        assert_eq!(place(Some("50%"), (80, 40)), Some((40, 10)));

        assert_eq!(place(Some("nonsense"), (96, 40)), Some((40, 10)));

        assert_eq!(place(Some("40"), (96, 40)), None, "an icon stays text");

        let _ = std::fs::remove_file(path);
    }

    fn sent(pictures: &mut Pictures) -> String {
        String::from_utf8(pictures.send()).unwrap()
    }

    #[test]
    fn a_picture_is_sent_once_and_dropped_with_its_page() {
        let mut pictures = Pictures::new(true);

        let path = picture("sent", 480, 240);

        pictures.begin_page();

        let frame = pictures.frame(&path, None, (96, 40)).unwrap();

        pictures.end_page();

        assert!(!pictures.ready(frame));

        let first = sent(&mut pictures);

        assert!(first.starts_with(&format!("\x1b_Ga=T,U=1,f=100,i={},p=1,c={},r={},q=2,m=", frame.id, frame.cols, frame.rows)), "{first:.80}");

        assert!(pictures.ready(frame) && pictures.send().is_empty(), "the terminal has it now");

        // The window is made narrower: the page has the picture at another size.
        pictures.begin_page();

        let smaller = pictures.frame(&path, None, (20, 40)).unwrap();

        pictures.end_page();

        assert!(!pictures.ready(smaller) && smaller.id != frame.id);

        let drop = format!("\x1b_Ga=d,d=I,i={},q=2\x1b\\", frame.id);

        assert!(sent(&mut pictures).starts_with(&format!("{drop}\x1b_Ga=T,U=1,f=100,i={},", smaller.id)));

        pictures.forget();

        assert_eq!(sent(&mut pictures), format!("\x1b_Ga=d,d=I,i={},q=2\x1b\\", smaller.id));

        let _ = std::fs::remove_file(path);
    }

    /// Zooming the font leaves the picture on as many cells, with more pixels.
    #[test]
    fn a_picture_is_sent_again_when_the_font_gets_larger() {
        let mut pictures = Pictures::new(true);

        let path = picture("zoom", 1920, 960);

        pictures.measure_cell((800, 400), (100, 25));

        let before = pictures.frame(&path, None, (40, 20)).unwrap();

        assert!(!pictures.ready(before));

        let small = sent(&mut pictures);

        let generation = pictures.generation;

        pictures.measure_cell((1600, 800), (100, 25));

        assert_ne!(pictures.generation, generation, "the page is laid out again");

        let after = pictures.frame(&path, None, (40, 20)).unwrap();

        assert_eq!((after.cols, after.rows), (before.cols, before.rows));

        assert!(!pictures.ready(after));

        let large = sent(&mut pictures);

        assert!(large.contains(&format!("a=d,d=I,i={}", before.id)) && large.len() > small.len(), "{} and {}", small.len(), large.len());

        let _ = std::fs::remove_file(path);
    }

    /// Each waiting for the other's size would send them in turns for ever.
    #[test]
    fn one_file_at_two_sizes_is_sent_twice_and_then_no_more() {
        let mut pictures = Pictures::new(true);

        let path = picture("twice", 960, 480);

        let small = pictures.frame(&path, Some("240"), (96, 40)).unwrap();

        let large = pictures.frame(&path, Some("480"), (96, 40)).unwrap();

        assert_ne!(small, large);

        assert!(!pictures.ready(small) && !pictures.ready(large));

        assert!(!pictures.send().is_empty());

        assert!(pictures.ready(small) && pictures.ready(large) && pictures.send().is_empty());

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn what_is_no_picture_is_left_as_text() {
        let path = std::env::temp_dir().join("ocode_picture_broken.png");

        let whole = std::fs::read(picture("whole", 480, 240)).unwrap();

        // The header says what it is, and then there is nothing more.
        std::fs::write(&path, &whole[..60]).unwrap();

        let mut pictures = Pictures::new(true);

        let before = pictures.generation;

        if let Some(frame) = pictures.frame(&path, None, (96, 40)) {
            assert!(!pictures.ready(frame));

            assert!(pictures.send().is_empty());

            assert_ne!(pictures.generation, before, "the page has to be laid out again");
        }

        assert_eq!(pictures.frame(&path, None, (96, 40)), None);

        assert_eq!(pictures.frame(Path::new("/no/such/file.png"), None, (96, 40)), None);

        assert_eq!(Pictures::new(false).frame(&picture("off", 480, 240), None, (96, 40)), None);

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn every_cell_names_its_piece_in_one_column() {
        let frame = Frame { id: FIRST_ID + 1, cols: 3, rows: 2 };

        assert_eq!(frame.row(1), "\u{10eeee}\u{30d}\u{305}\u{10eeee}\u{30d}\u{30d}\u{10eeee}\u{30d}\u{30e}");

        assert_eq!(crate::measure::width(&frame.row(1)), 3);

        assert_eq!(frame.colour(), Color::Rgb(0x0c, 0x0d, 0x01));
    }
}
