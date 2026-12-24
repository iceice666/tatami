//! The positions of the parts of the Launchpad.
//!
//! The view draws with these positions, and the mouse handling uses the same positions.

use iced::{Point, Rectangle, Size, Vector};

const TOP: f32 = 120.0;
const BOTTOM: f32 = 70.0;
const SIDE: f32 = 80.0;
/// The space between a cell and the highlight in it.
pub const CELL_MARGIN: f32 = 8.0;
const DOT: f32 = 28.0;

pub const ROW_HEIGHT: f32 = 48.0;
/// The width of the button at the end of a row.
pub const ROW_ACTION: f32 = 170.0;
/// The height of the part of a folder that has the name.
pub const FOLDER_TITLE: f32 = 72.0;
const FOLDER_PADDING: f32 = 24.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Grid {
    pub origin: Point,
    pub columns: usize,
    pub rows: usize,
    pub cell: Size,
}

impl Grid {
    pub fn len(&self) -> usize {
        self.columns * self.rows
    }

    pub fn size(&self) -> Size {
        Size::new(
            self.cell.width * self.columns as f32,
            self.cell.height * self.rows as f32,
        )
    }

    /// The highlight of the cell. Only this part of the cell reacts to a click.
    pub fn highlight(&self, index: usize) -> Rectangle {
        let column = (index % self.columns) as f32;
        let row = (index / self.columns) as f32;
        let width = (self.cell.width - 2.0 * CELL_MARGIN).min(150.0);
        Rectangle::new(
            self.origin
                + Vector::new(
                    self.cell.width * column + (self.cell.width - width) / 2.0,
                    self.cell.height * row + CELL_MARGIN,
                ),
            Size::new(width, self.cell.height - 2.0 * CELL_MARGIN),
        )
    }

    pub fn cell_at(&self, point: Point) -> Option<usize> {
        (0..self.len()).find(|index| self.highlight(*index).contains(point))
    }

    /// The nearest cell, and the horizontal position in it from 0 to 1.
    pub fn nearest(&self, point: Point) -> (usize, f32) {
        let x = (point.x - self.origin.x) / self.cell.width;
        let y = (point.y - self.origin.y) / self.cell.height;
        let column = x.floor().clamp(0.0, self.columns as f32 - 1.0);
        let row = y.floor().clamp(0.0, self.rows as f32 - 1.0);
        (
            row as usize * self.columns + column as usize,
            (x - column).clamp(0.0, 1.0),
        )
    }
}

pub fn search(screen: Size) -> Rectangle {
    centered(screen, 44.0, Size::new(380.0, 44.0))
}

pub fn apps(screen: Size) -> Grid {
    let area = Size::new(screen.width - 2.0 * SIDE, screen.height - TOP - BOTTOM);
    let columns = (area.width / 130.0).floor().clamp(1.0, 7.0);
    let rows = (area.height / 135.0).floor().clamp(1.0, 5.0);
    let cell = Size::new(
        (area.width / columns).min(190.0),
        (area.height / rows).min(165.0),
    );
    Grid {
        origin: Point::new(
            (screen.width - cell.width * columns) / 2.0,
            TOP + (area.height - cell.height * rows) / 2.0,
        ),
        columns: columns as usize,
        rows: rows as usize,
        cell,
    }
}

/// The panel of an open folder, and the grid in it. The grid has space for all apps.
pub fn folder(screen: Size, count: usize) -> (Rectangle, Grid) {
    let columns = if count > 20 { 7 } else { count.clamp(3, 5) };
    let rows = count.div_ceil(columns).max(1);
    let area = screen.height - TOP - BOTTOM - FOLDER_TITLE - FOLDER_PADDING;
    let cell = Size::new(
        ((screen.width - 2.0 * SIDE) / columns as f32).min(170.0),
        (area / rows as f32).min(155.0),
    );
    let mut grid = Grid {
        origin: Point::ORIGIN,
        columns,
        rows,
        cell,
    };
    let size = grid.size() + Size::new(2.0 * FOLDER_PADDING, FOLDER_TITLE + FOLDER_PADDING);
    let top = TOP + (screen.height - TOP - BOTTOM - size.height) / 2.0;
    let panel = centered(screen, top, size);
    grid.origin = panel.position() + Vector::new(FOLDER_PADDING, FOLDER_TITLE);
    (panel, grid)
}

/// The list of the projects page. The height is a whole number of rows.
pub fn list(screen: Size) -> Rectangle {
    let rows = ((screen.height - TOP - BOTTOM - 40.0) / ROW_HEIGHT)
        .floor()
        .max(1.0);
    let width = (screen.width - 2.0 * SIDE).min(820.0);
    centered(screen, TOP, Size::new(width, rows * ROW_HEIGHT))
}

pub fn dots(screen: Size, count: usize) -> Rectangle {
    let size = Size::new(DOT * count as f32, DOT);
    centered(screen, screen.height - BOTTOM + 14.0, size)
}

pub fn dot_at(screen: Size, count: usize, point: Point) -> Option<usize> {
    let area = dots(screen, count);
    area.contains(point)
        .then(|| (((point.x - area.x) / DOT) as usize).min(count - 1))
}

fn centered(screen: Size, top: f32, size: Size) -> Rectangle {
    Rectangle::new(Point::new((screen.width - size.width) / 2.0, top), size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grids_fit_on_the_screen() {
        for (width, height) in [(1504.0, 1002.0), (1920.0, 1080.0), (800.0, 600.0)] {
            let screen = Size::new(width, height);
            let area = Rectangle::with_size(screen);
            let grid = apps(screen);
            assert!(Rectangle::new(grid.origin, grid.size()).is_within(&area));
            for count in [1, 5, 20, 21, 50] {
                let (panel, grid) = folder(screen, count);
                assert!(grid.len() >= count);
                assert!(panel.is_within(&area), "{count} apps on {screen:?}");
            }
        }
    }

    #[test]
    fn finds_the_cell_of_a_point() {
        let grid = apps(Size::new(1504.0, 1002.0));
        assert_eq!((grid.columns, grid.rows), (7, 5));
        for index in 0..grid.len() {
            let center = grid.highlight(index).center();
            assert_eq!(grid.cell_at(center), Some(index));
            assert_eq!(grid.nearest(center), (index, 0.5));
        }
        assert_eq!(grid.cell_at(grid.origin), None);
        assert_eq!(grid.nearest(Point::ORIGIN), (0, 0.0));
    }
}
