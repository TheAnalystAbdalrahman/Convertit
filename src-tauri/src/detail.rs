//! Finds the parts of a photographed page that hold fine detail: print, stamps, handwriting
//! (#260). A PDF made from photos keeps these sharper than the paper around them.
//!
//! The photo is read as grey at a working size ([`WORK_SIDE`] on its long side) and cut into
//! cells of [`CELL`] pixels. In each cell a pixel is ink when it is much darker than the
//! paper near it, and a cell is marked when ink crosses its rows and columns as strokes
//! do: a line of text gives many crossings, while a shadow, the page's edge or a pale
//! printed pattern gives few. Marked cells with fewer than two marked neighbours are dropped as noise,
//! the rest grow by a cell so a stroke at a cell's edge is whole, and the result is covered
//! with a few rectangles.
//!
//! This is a rule of thumb, not recognition. It misses faint marks, such as a number
//! punched through the paper, and takes some dark decoration for detail.

#![cfg_attr(not(test), allow(dead_code))]

use image::DynamicImage;
use image::imageops;

/// The photo's long side while it is searched, in pixels.
const WORK_SIDE: u32 = 1024;
/// A cell's side, in pixels of the working size.
const CELL: usize = 16;
/// A pixel is ink when it is darker than this many hundredths of the paper near it.
const INK_PERCENT: u32 = 55;
/// The paper in a cell is the brightness this many of its 256 pixels are no brighter than.
const PAPER_RANK: usize = 230;
/// A cell is marked when its rows and columns are crossed by at least this many strokes.
const MIN_STROKES: u32 = 10;
/// A marked cell is kept when at least this many of the eight around it are marked.
const MIN_NEIGHBOURS: usize = 2;
/// Two rectangles become one when that covers at most this many hundredths of what they
/// cover apart.
const MERGE_PERCENT: u64 = 130;
/// The longest side searched, in pixels: the longest a JPEG can have. A larger photo is
/// said to have no detail, as it cannot become a page either.
const MAX_SIDE: u32 = 65_535;
/// The most rectangles a page is given. Beyond it the two that waste least are joined.
pub const MAX_AREAS: usize = 12;

/// A rectangle of the photo, in its own pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Area {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Where a photo holds fine detail.
#[derive(Debug, Clone, PartialEq)]
pub struct Detail {
    /// Rectangles that cover the detail, none overlapping another's inside by much. Empty
    /// for a page with none.
    pub areas: Vec<Area>,
    /// How much of the photo is detail, from 0 to 1: the cells marked, not the rectangles.
    pub share: f64,
}

/// A rectangle of cells: `x0..x1` by `y0..y1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cells {
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
}

impl Cells {
    fn area(self) -> u64 {
        ((self.x1 - self.x0) * (self.y1 - self.y0)) as u64
    }

    fn around(self, other: Self) -> Self {
        Self {
            x0: self.x0.min(other.x0),
            y0: self.y0.min(other.y0),
            x1: self.x1.max(other.x1),
            y1: self.y1.max(other.y1),
        }
    }

    /// What the two cover together, counting cells in both once.
    fn covered_with(self, other: Self) -> u64 {
        let across = self.x1.min(other.x1).saturating_sub(self.x0.max(other.x0));
        let down = self.y1.min(other.y1).saturating_sub(self.y0.max(other.y0));
        self.area() + other.area() - (across * down) as u64
    }
}

/// A grid of cells, `across` by `down`, each marked or not.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Grid {
    across: usize,
    down: usize,
    marked: Vec<bool>,
}

impl Grid {
    fn at(&self, x: usize, y: usize) -> bool {
        self.marked[y * self.across + x]
    }

    /// How many of the cells around `(x, y)`, and the cell itself, are marked.
    fn near(&self, x: usize, y: usize) -> usize {
        let mut found = 0;
        for near_y in y.saturating_sub(1)..(y + 2).min(self.down) {
            for near_x in x.saturating_sub(1)..(x + 2).min(self.across) {
                found += usize::from(self.at(near_x, near_y));
            }
        }
        found
    }

    /// The grid with `keep` deciding each cell from its place.
    fn remade(&self, keep: impl Fn(usize, usize) -> bool) -> Self {
        let marked = (0..self.down)
            .flat_map(|y| (0..self.across).map(move |x| (x, y)))
            .map(|(x, y)| keep(x, y))
            .collect();
        Self {
            across: self.across,
            down: self.down,
            marked,
        }
    }

    /// Without marked cells that stand nearly alone.
    fn without_noise(&self) -> Self {
        self.remade(|x, y| self.at(x, y) && self.near(x, y) > MIN_NEIGHBOURS)
    }

    /// With every cell beside a marked one marked too.
    fn grown(&self) -> Self {
        self.remade(|x, y| self.near(x, y) > 0)
    }

    fn share(&self) -> f64 {
        if self.marked.is_empty() {
            return 0.0;
        }
        self.marked.iter().filter(|&&cell| cell).count() as f64 / self.marked.len() as f64
    }

    /// Rectangles that cover exactly the marked cells, none overlapping: each run of
    /// marked cells in a row, taken down for as long as the whole run is marked.
    fn cover(&self) -> Vec<Cells> {
        let mut left = self.marked.clone();
        let mut found = Vec::new();
        for y0 in 0..self.down {
            let mut x0 = 0;
            while x0 < self.across {
                if !left[y0 * self.across + x0] {
                    x0 += 1;
                    continue;
                }
                let mut x1 = x0;
                while x1 < self.across && left[y0 * self.across + x1] {
                    x1 += 1;
                }
                let mut y1 = y0 + 1;
                while y1 < self.down && (x0..x1).all(|x| left[y1 * self.across + x]) {
                    y1 += 1;
                }
                for y in y0..y1 {
                    left[y * self.across + x0..y * self.across + x1].fill(false);
                }
                found.push(Cells { x0, y0, x1, y1 });
                x0 = x1;
            }
        }
        found
    }
}

/// `areas` with pairs joined, the least wasteful first, while joining a pair covers at most
/// [`MERGE_PERCENT`] of what the two cover apart, and then until at most `most` are left.
fn merged(mut areas: Vec<Cells>, most: usize) -> Vec<Cells> {
    loop {
        // The pair whose joined rectangle is smallest for what the two cover.
        let mut best: Option<(u64, u64, usize, usize)> = None;
        for first in 0..areas.len() {
            for second in first + 1..areas.len() {
                let joined = areas[first].around(areas[second]).area();
                let apart = areas[first].covered_with(areas[second]);
                let better = best.is_none_or(|(best_joined, best_apart, ..)| {
                    joined * best_apart < best_joined * apart
                });
                if better {
                    best = Some((joined, apart, first, second));
                }
            }
        }
        let Some((joined, apart, first, second)) = best else {
            return areas;
        };
        if joined * 100 > apart * MERGE_PERCENT && areas.len() <= most {
            return areas;
        }
        areas[first] = areas[first].around(areas[second]);
        areas.remove(second);
    }
}

/// The cells of `grey`, `width` pixels across, that strokes of ink cross. A strip narrower
/// than a cell at the right or the bottom is left out.
fn marked_cells(grey: &[u8], width: usize) -> Grid {
    let height = grey.len().checked_div(width).unwrap_or(0);
    let (across, down) = (width / CELL, height / CELL);
    let pixel = |x: usize, y: usize| grey[y * width + x];

    // The paper's brightness in each cell: near its brightest, so ink does not lower it.
    let mut paper = vec![0u8; across * down];
    for cell_y in 0..down {
        for cell_x in 0..across {
            let mut counts = [0usize; 256];
            for y in cell_y * CELL..(cell_y + 1) * CELL {
                for x in cell_x * CELL..(cell_x + 1) * CELL {
                    counts[usize::from(pixel(x, y))] += 1;
                }
            }
            let mut below = 0;
            let level = counts.iter().position(|&count| {
                below += count;
                below >= PAPER_RANK
            });
            paper[cell_y * across + cell_x] = level.unwrap_or(255) as u8;
        }
    }

    let mut marked = vec![false; across * down];
    for cell_y in 0..down {
        for cell_x in 0..across {
            // The brightest paper in this cell and those around it: a cell full of ink
            // still has paper beside it.
            let mut near = 0;
            for near_y in cell_y.saturating_sub(1)..(cell_y + 2).min(down) {
                for near_x in cell_x.saturating_sub(1)..(cell_x + 2).min(across) {
                    near = near.max(paper[near_y * across + near_x]);
                }
            }
            let ink = |x: usize, y: usize| {
                let value = pixel(cell_x * CELL + x, cell_y * CELL + y);
                u32::from(value) * 100 < u32::from(near) * INK_PERCENT
            };
            // A stroke is entered and left: two changes along a row or a column. One change
            // alone is an edge, such as the page's own.
            let mut strokes = 0;
            for line in 0..CELL {
                let (mut along_row, mut along_column) = (0, 0);
                for step in 1..CELL {
                    along_row += u32::from(ink(step, line) != ink(step - 1, line));
                    along_column += u32::from(ink(line, step) != ink(line, step - 1));
                }
                strokes += along_row / 2 + along_column / 2;
            }
            marked[cell_y * across + cell_x] = strokes >= MIN_STROKES;
        }
    }
    Grid {
        across,
        down,
        marked,
    }
}

/// Where `image` holds fine detail. A photo with a side of no pixels, or of more than
/// [`MAX_SIDE`], has none, and so has one too thin to hold a cell at its working size.
pub fn find(image: &DynamicImage) -> Detail {
    let (width, height) = (image.width(), image.height());
    let none = Detail {
        areas: Vec::new(),
        share: 0.0,
    };
    let longest = width.max(height);
    if width == 0 || height == 0 || longest > MAX_SIDE {
        return none;
    }
    let side = |pixels: u32| {
        let scaled = u64::from(pixels) * u64::from(WORK_SIDE) / u64::from(longest);
        (scaled as u32).max(1)
    };
    if longest > WORK_SIDE && side(width.min(height)) < CELL as u32 {
        return none;
    }
    let grey = image.to_luma8();
    let work = if longest > WORK_SIDE {
        imageops::thumbnail(&grey, side(width), side(height))
    } else {
        grey
    };
    let (work_width, work_height) = (work.width(), work.height());
    // A buffer may hold more bytes than its pixels take.
    let pixels = &work.as_raw()[..work_width as usize * work_height as usize];
    let grid = marked_cells(pixels, work_width as usize)
        .without_noise()
        .grown();
    // A cell's edge in the photo's own pixels, never outside it. A working pixel stands for
    // the photo's pixels from its own edge up to the next one's, so an area's near edges
    // are rounded down and its far edges up. Scaling down works those edges out in its own
    // way, which can differ by a pixel, so a scaled photo's areas reach one pixel further
    // each way: no pixel that marked a cell is left out.
    let spare = u64::from(longest > WORK_SIDE);
    let edge = |cell: usize, work: u32, own: u32, far: bool| {
        let scaled = (cell * CELL) as u64 * u64::from(own);
        let pixels = if far {
            scaled.div_ceil(u64::from(work)) + spare
        } else {
            (scaled / u64::from(work)).saturating_sub(spare)
        };
        pixels.min(u64::from(own)) as u32
    };
    let across = |cell: usize, far: bool| edge(cell, work_width, width, far);
    let down = |cell: usize, far: bool| edge(cell, work_height, height, far);
    let areas = merged(grid.cover(), MAX_AREAS)
        .into_iter()
        .map(|cells| Area {
            x: across(cells.x0, false),
            y: down(cells.y0, false),
            width: across(cells.x1, true) - across(cells.x0, false),
            height: down(cells.y1, true) - down(cells.y0, false),
        })
        .filter(|area| area.width > 0 && area.height > 0)
        .collect();
    Detail {
        areas,
        share: grid.share(),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use image::{GrayImage, Luma, Rgb, RgbImage};

    /// Pale paper with a faint printed pattern of waves, as a security background has.
    pub(crate) fn paper(width: u32, height: u32) -> GrayImage {
        GrayImage::from_fn(width, height, |x, y| {
            let wave = ((f64::from(x) / 7.0).sin() + (f64::from(y) / 5.0).cos()) * 12.0;
            Luma([(225.0 + wave) as u8])
        })
    }

    /// Lines of dark strokes, as print is, over `area` of `page`.
    pub(crate) fn print(page: &mut GrayImage, area: Area) {
        for y in area.y..area.y + area.height {
            for x in area.x..area.x + area.width {
                // Lines 10 pixels tall with gaps of 6, in strokes 3 wide with gaps of 4.
                if (y - area.y) % 16 < 10 && (x - area.x) % 7 < 3 {
                    page.put_pixel(x, y, Luma([40]));
                }
            }
        }
    }

    fn found(page: GrayImage) -> Detail {
        find(&DynamicImage::ImageLuma8(page))
    }

    fn holds(outer: Area, inner: Area) -> bool {
        outer.x <= inner.x
            && outer.y <= inner.y
            && outer.x + outer.width >= inner.x + inner.width
            && outer.y + outer.height >= inner.y + inner.height
    }

    fn area(x: u32, y: u32, width: u32, height: u32) -> Area {
        Area {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn paper_with_a_faint_pattern_has_no_detail() {
        let detail = found(paper(1024, 720));
        assert_eq!(detail.areas, []);
        assert_eq!(detail.share, 0.0);
        let flat = found(GrayImage::from_pixel(640, 480, Luma([128])));
        assert_eq!(flat.areas, []);
        let black = found(GrayImage::new(640, 480));
        assert_eq!(black.areas, []);
    }

    #[test]
    fn print_is_found_where_it_is_and_little_more() {
        let mut page = paper(1024, 720);
        let text = area(320, 208, 256, 96);
        print(&mut page, text);
        let detail = found(page);
        assert_eq!(detail.areas.len(), 1, "{detail:?}");
        let around = detail.areas[0];
        assert!(holds(around, text), "{around:?}");
        // No more than the cell grown on each side, and one more for a stroke at an edge.
        let widest = area(text.x - 32, text.y - 32, text.width + 64, text.height + 64);
        assert!(holds(widest, around), "{around:?}");
        assert!(detail.share > 0.03 && detail.share < 0.12, "{detail:?}");
    }

    #[test]
    fn print_far_apart_is_found_apart_and_print_close_by_as_one() {
        let mut page = paper(1024, 720);
        let (left, right) = (area(48, 64, 128, 48), area(800, 600, 160, 64));
        print(&mut page, left);
        print(&mut page, right);
        let detail = found(page.clone());
        assert_eq!(detail.areas.len(), 2, "{detail:?}");
        for text in [left, right] {
            let around = detail.areas.iter().filter(|&&around| holds(around, text));
            assert_eq!(around.count(), 1, "{text:?} in {detail:?}");
        }
        // Lines a cell apart are grown into each other.
        let beside = area(48 + 128 + 16, 64, 128, 48);
        print(&mut page, beside);
        let detail = found(page);
        assert_eq!(detail.areas.len(), 2, "{detail:?}");
        let both = area(left.x, left.y, beside.x + beside.width - left.x, 48);
        assert!(detail.areas.iter().any(|&around| holds(around, both)));
    }

    #[test]
    fn an_edge_or_a_shadow_is_not_detail_and_dim_paper_still_shows_print() {
        // The page's edge against a dark table, straight and at a slant.
        let edge = GrayImage::from_fn(1024, 720, |x, y| {
            Luma([if x + y / 9 < 500 { 30 } else { 230 }])
        });
        assert_eq!(found(edge).areas, []);
        // A shadow that deepens across the page.
        let shadow = GrayImage::from_fn(1024, 720, |x, _| Luma([(60 + x / 6) as u8]));
        assert_eq!(found(shadow).areas, []);
        // Print on paper photographed in poor light: ink is darker than the paper by the
        // same part, not by the same amount.
        let mut dim = GrayImage::from_pixel(1024, 720, Luma([90]));
        let text = area(400, 304, 160, 64);
        for y in text.y..text.y + text.height {
            for x in (text.x..text.x + text.width).filter(|x| x % 7 < 3) {
                dim.put_pixel(x, y, Luma([30]));
            }
        }
        let detail = found(dim);
        assert_eq!(detail.areas.len(), 1, "{detail:?}");
        assert!(holds(detail.areas[0], text));
    }

    #[test]
    fn a_stray_mark_is_dropped_as_noise() {
        let mut page = paper(1024, 720);
        // Strokes within one cell, with no marked cell beside it.
        print(&mut page, area(512, 352, 16, 16));
        assert_eq!(found(page).areas, []);
    }

    #[test]
    fn areas_are_in_the_photo_s_own_pixels_at_any_size() {
        // The same page four times as large each way, in colour, and a small one.
        let mut small = paper(1024, 720);
        let text = area(320, 208, 256, 96);
        print(&mut small, text);
        let at_work_size = found(small.clone()).areas;
        let large = imageops::resize(&small, 4096, 2880, imageops::FilterType::Nearest);
        let colour = RgbImage::from_fn(4096, 2880, |x, y| {
            let value = large.get_pixel(x, y).0[0];
            Rgb([value, value, value])
        });
        let detail = find(&DynamicImage::ImageRgb8(colour));
        assert_eq!(detail.areas.len(), 1, "{detail:?}");
        let big = area(text.x * 4, text.y * 4, text.width * 4, text.height * 4);
        assert!(holds(detail.areas[0], big), "{detail:?}");
        let around = at_work_size[0];
        // A pixel further each way, for the scaling's own rounding.
        let scaled = area(
            around.x * 4 - 1,
            around.y * 4 - 1,
            around.width * 4 + 2,
            around.height * 4 + 2,
        );
        assert_eq!(detail.areas[0], scaled);

        // A photo smaller than the working size is searched as it is.
        let mut little = paper(200, 120);
        print(&mut little, area(64, 32, 64, 48));
        let detail = found(little);
        assert_eq!(detail.areas.len(), 1, "{detail:?}");
        assert!(holds(detail.areas[0], area(64, 32, 64, 48)));
        // One smaller than a cell, or with no pixels, has no cells to mark.
        assert_eq!(found(GrayImage::new(15, 400)).areas, []);
        assert_eq!(found(GrayImage::new(0, 0)).areas, []);
        assert_eq!(found(GrayImage::new(1, 60_000)).areas, []);
        // Nor has one with a side longer than any page's, whatever is on it.
        let mut long = GrayImage::from_pixel(65_536, 32, Luma([255]));
        print(&mut long, area(0, 0, 4096, 32));
        assert_eq!(found(long.clone()), found(GrayImage::new(0, 0)));
        let widest = imageops::crop_imm(&long, 0, 0, 65_535, 32).to_image();
        assert_eq!(found(widest).areas, []);
    }

    #[test]
    fn an_area_holds_every_pixel_of_the_photo_that_marked_its_cells() {
        // A photo a hair larger than the working size: its pixels and the working pixels
        // do not line up, and the print ends where the last whole cell does.
        let (width, height) = (1025u32, 1000u32);
        let at_work = |x: u32, y: u32| (x * 1024 / width, y * 999 / height);
        let page = GrayImage::from_fn(width, height, |x, y| {
            let (work_x, work_y) = at_work(x, y);
            let print = (320..448).contains(&work_x)
                && (944..992).contains(&work_y)
                && (work_x - 320) % 7 < 3;
            Luma([if print { 40 } else { 255 }])
        });
        let detail = found(page.clone());
        assert_eq!(detail.areas.len(), 1, "{detail:?}");
        let around = detail.areas[0];
        for (x, y, pixel) in page.enumerate_pixels() {
            let inside = (around.x..around.x + around.width).contains(&x)
                && (around.y..around.y + around.height).contains(&y);
            assert!(pixel.0[0] == 255 || inside, "({x}, {y}) outside {around:?}");
        }
        assert!(around.x + around.width <= width && around.y + around.height <= height);
    }

    #[test]
    fn an_area_reaches_the_pixels_scaling_down_reads_past_a_cell_s_edge() {
        // Scaled to 1024 by 1023, working row 1007 reads the photo's rows 1343 and 1344,
        // one past where the last whole cell ends by plain division.
        let page = GrayImage::from_fn(1365, 1364, |x, y| {
            let work_x = x * 1024 / 1365;
            let print =
                (320..448).contains(&work_x) && (1280..1345).contains(&y) && (work_x - 320) % 7 < 3;
            Luma([if print { 40 } else { 255 }])
        });
        let detail = found(page.clone());
        assert_eq!(detail.areas.len(), 1, "{detail:?}");
        let around = detail.areas[0];
        assert!(around.y + around.height >= 1345, "{around:?}");
        for (x, y, pixel) in page.enumerate_pixels() {
            let inside = (around.x..around.x + around.width).contains(&x)
                && (around.y..around.y + around.height).contains(&y);
            assert!(pixel.0[0] == 255 || inside, "({x}, {y}) outside {around:?}");
        }
    }

    #[test]
    fn paper_is_the_brightness_230_of_a_cell_s_pixels_do_not_exceed() {
        // 230 dark pixels and 26 bright ones in every cell: the paper is the dark, so
        // nothing is ink. One more bright pixel and the bright is the paper.
        let cell = |bright: u32| {
            GrayImage::from_fn(48, 48, move |x, y| {
                let (x, y) = (x % 16, y % 16);
                let light = (1..14).contains(&x) && (y == 1 || y == 3) || (y == 5 && x < bright);
                Luma([if light { 255 } else { 40 }])
            })
        };
        assert_eq!(found(cell(0)).share, 0.0);
        assert!(found(cell(1)).share > 0.0);
    }

    #[test]
    fn a_buffer_with_spare_bytes_is_read_as_its_pixels() {
        let mut bytes = vec![255u8; 256];
        bytes.extend((0..768).map(|at| if at % 16 % 7 < 3 { 40 } else { 255 }));
        let padded = GrayImage::from_raw(16, 16, bytes.clone()).unwrap();
        bytes.truncate(256);
        let exact = GrayImage::from_raw(16, 16, bytes).unwrap();
        assert_eq!(found(padded), found(exact));
    }

    #[test]
    fn every_area_is_inside_the_photo_and_a_busy_page_gets_few() {
        // Print in a checkerboard of patches: far more runs than a page is given areas.
        let mut page = paper(1000, 700);
        let mut patches = 0;
        for row in 0..6 {
            for column in 0..9 {
                if (row + column) % 2 == 0 {
                    print(&mut page, area(16 + column * 108, 16 + row * 112, 48, 48));
                    patches += 1;
                }
            }
        }
        let detail = found(page);
        assert!(patches > MAX_AREAS);
        assert!(!detail.areas.is_empty() && detail.areas.len() <= MAX_AREAS);
        for around in &detail.areas {
            assert!(around.width > 0 && around.height > 0);
            assert!(around.x + around.width <= 1000 && around.y + around.height <= 700);
        }
        // A page printed all over is one area, nearly all of it.
        let mut full = paper(1024, 720);
        print(&mut full, area(0, 0, 1024, 720));
        let detail = found(full);
        assert_eq!(detail.areas.len(), 1);
        assert!(detail.share > 0.95, "{detail:?}");
        assert_eq!(detail.areas[0], area(0, 0, 1024, 720));
    }

    #[test]
    fn rectangles_cover_the_marked_cells_exactly_and_join_when_little_is_wasted() {
        let rows = [
            "##..#", //
            "##..#", //
            ".#...", //
            ".....", //
        ];
        let grid = Grid {
            across: 5,
            down: 4,
            marked: rows.concat().bytes().map(|cell| cell == b'#').collect(),
        };
        let cells = |x0, y0, x1, y1| Cells { x0, y0, x1, y1 };
        let cover = grid.cover();
        assert_eq!(
            cover,
            [cells(0, 0, 2, 2), cells(4, 0, 5, 2), cells(1, 2, 2, 3)]
        );
        // The L joins into its 2 by 3 box (6 cells for 5); the column stays apart.
        assert_eq!(
            merged(cover.clone(), MAX_AREAS),
            [cells(0, 0, 2, 3), cells(4, 0, 5, 2)]
        );
        // Asked for one, everything is joined.
        assert_eq!(merged(cover, 1), [cells(0, 0, 5, 3)]);
        assert_eq!(merged(Vec::new(), 1), []);
    }

    /// Run by hand on a folder of real photos named by `CONVERTIT_PHOTO_SAMPLE`.
    #[test]
    #[ignore = "needs a folder of real photos"]
    fn sample_folder_report() {
        let Some(folder) = std::env::var_os("CONVERTIT_PHOTO_SAMPLE") else {
            return;
        };
        let mut sources: Vec<_> = std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        sources.sort();
        for (index, source) in sources.iter().enumerate() {
            let bytes = std::fs::read(source).unwrap();
            let image = crate::image_convert::decode(&bytes).unwrap().image;
            let detail = find(&image);
            let pixels = f64::from(image.width()) * f64::from(image.height());
            let covered: f64 = detail
                .areas
                .iter()
                .map(|area| f64::from(area.width) * f64::from(area.height))
                .sum();
            println!(
                "page {:>2}: share {:.3}, {} areas covering {:.2}",
                index + 1,
                detail.share,
                detail.areas.len(),
                covered / pixels
            );
        }
    }
}
