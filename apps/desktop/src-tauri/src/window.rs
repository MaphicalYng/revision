//! Window placement maths, split from Tauri so it can be tested directly.
//!
//! Behaviour copied from `resolveWindowPlacement` in
//! `src/desktop/settings.ts`:
//!
//! - no saved placement → default size, centred;
//! - saved placement → restore size and maximized state; restore `x`/`y` only
//!   when the whole rectangle fits inside one monitor's work area, otherwise
//!   keep the size and centre the window;
//! - the default size never exceeds the primary work area (small screens);
//! - the minimum size shrinks with the work area too, so a 1024×700 floor
//!   cannot exceed a small display's usable area.

/// A rectangle in logical (device-independent) pixels, like Electron's
/// `workArea` / `Bounds`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i64,
    pub y: i64,
    pub width: i64,
    pub height: i64,
}

impl Rect {
    pub const fn new(x: i64, y: i64, width: i64, height: i64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn contains(&self, x: i64, y: i64, width: i64, height: i64) -> bool {
        x >= self.x
            && y >= self.y
            && x + width <= self.x + self.width
            && y + height <= self.y + self.height
    }
}

/// Default window size before clamping to the screen.
pub const DEFAULT_WIDTH: i64 = 1440;
pub const DEFAULT_HEIGHT: i64 = 900;
/// Smallest usable window before clamping to the screen.
pub const MIN_WIDTH: i64 = 1024;
pub const MIN_HEIGHT: i64 = 700;

/// Resolved placement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    pub width: i64,
    pub height: i64,
    pub min_width: i64,
    pub min_height: i64,
    pub x: Option<i64>,
    pub y: Option<i64>,
    pub maximized: bool,
    pub center: bool,
}

/// Saved placement (the settings-file shape).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SavedPlacement {
    pub width: i64,
    pub height: i64,
    pub maximized: bool,
    pub x: Option<i64>,
    pub y: Option<i64>,
}

/// Work area used when the primary monitor cannot be queried.
pub const FALLBACK_WORK_AREA: Rect = Rect::new(0, 0, DEFAULT_WIDTH, DEFAULT_HEIGHT);

/// Resolve the placement for a new main window.
///
/// `work_areas` is every monitor's usable area; `primary` is the monitor the
/// window should land on when it is centred or its saved position is stale.
pub fn resolve(saved: Option<SavedPlacement>, work_areas: &[Rect], primary: Rect) -> Placement {
    let Some(saved) = saved else {
        return Placement {
            width: DEFAULT_WIDTH.min(primary.width.max(1)),
            height: DEFAULT_HEIGHT.min(primary.height.max(1)),
            min_width: MIN_WIDTH.min(primary.width.max(1)),
            min_height: MIN_HEIGHT.min(primary.height.max(1)),
            x: None,
            y: None,
            maximized: false,
            center: true,
        };
    };

    let (x, y, center) = match (saved.x, saved.y) {
        (Some(x), Some(y)) => {
            if work_areas
                .iter()
                .any(|area| area.contains(x, y, saved.width, saved.height))
            {
                (Some(x), Some(y), false)
            } else {
                (None, None, true)
            }
        }
        _ => (None, None, true),
    };

    // A saved size larger than the target screen would open partly off-screen;
    // clamp it while keeping the saved aspect of the restore.
    let width = saved.width.min(primary.width.max(1));
    let height = saved.height.min(primary.height.max(1));

    Placement {
        width,
        height,
        min_width: MIN_WIDTH.min(primary.width.max(1)),
        min_height: MIN_HEIGHT.min(primary.height.max(1)),
        x,
        y,
        maximized: saved.maximized,
        center,
    }
}

/// The work area that currently contains the resolved window.
pub fn target_work_area(placement: &Placement, work_areas: &[Rect], primary: Rect) -> Rect {
    let (Some(x), Some(y)) = (placement.x, placement.y) else {
        return primary;
    };
    work_areas
        .iter()
        .copied()
        .find(|area| area.contains(x, y, placement.width, placement.height))
        .unwrap_or(primary)
}

/// Convert a monitor rectangle in physical pixels to logical pixels.
///
/// Electron reports DIP; Tauri reports physical pixels plus a scale factor.
/// Rounding is toward zero, matching a 2× display's 2880 → 1440.
pub fn to_logical(rect: Rect, scale_factor: f64) -> Rect {
    if scale_factor <= 0.0 || !scale_factor.is_finite() {
        return rect;
    }
    Rect {
        x: (rect.x as f64 / scale_factor).round() as i64,
        y: (rect.y as f64 / scale_factor).round() as i64,
        width: (rect.width as f64 / scale_factor).round() as i64,
        height: (rect.height as f64 / scale_factor).round() as i64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAPTOP: Rect = Rect::new(0, 25, 1440, 875);
    const EXTERNAL: Rect = Rect::new(1440, 0, 2560, 1400);

    fn saved(width: i64, height: i64, x: Option<i64>, y: Option<i64>) -> SavedPlacement {
        SavedPlacement {
            width,
            height,
            maximized: false,
            x,
            y,
        }
    }

    #[test]
    fn first_launch_is_centred_at_the_default_size() {
        let placement = resolve(None, &[LAPTOP], LAPTOP);
        assert_eq!((placement.width, placement.height), (1440, 875));
        assert!(placement.center);
        assert_eq!(placement.x, None);
        assert!(!placement.maximized);
        assert_eq!((placement.min_width, placement.min_height), (1024, 700));
    }

    #[test]
    fn a_saved_position_inside_one_work_area_is_restored() {
        let placement = resolve(
            Some(saved(1200, 800, Some(200), Some(80))),
            &[LAPTOP, EXTERNAL],
            LAPTOP,
        );
        assert_eq!((placement.x, placement.y), (Some(200), Some(80)));
        assert!(!placement.center);
        assert_eq!((placement.width, placement.height), (1200, 800));
    }

    #[test]
    fn a_saved_position_on_a_second_monitor_is_restored() {
        let placement = resolve(
            Some(saved(1600, 1000, Some(1600), Some(60))),
            &[LAPTOP, EXTERNAL],
            LAPTOP,
        );
        assert_eq!((placement.x, placement.y), (Some(1600), Some(60)));
        assert!(!placement.center);
        assert_eq!(
            target_work_area(&placement, &[LAPTOP, EXTERNAL], LAPTOP),
            EXTERNAL
        );
    }

    #[test]
    fn a_stale_position_falls_back_to_centred_with_the_saved_size() {
        // The monitor it was on is gone.
        let placement = resolve(
            Some(saved(1200, 800, Some(4000), Some(300))),
            &[LAPTOP],
            LAPTOP,
        );
        assert_eq!((placement.x, placement.y), (None, None));
        assert!(placement.center);
        assert_eq!((placement.width, placement.height), (1200, 800));
    }

    #[test]
    fn a_partially_offscreen_rectangle_is_not_restored() {
        let placement = resolve(
            Some(saved(1200, 800, Some(900), Some(300))),
            &[LAPTOP],
            LAPTOP,
        );
        assert!(placement.center);
        assert_eq!(placement.x, None);
    }

    #[test]
    fn saved_size_is_clamped_to_a_smaller_screen() {
        let small = Rect::new(0, 0, 1280, 720);
        let placement = resolve(Some(saved(2000, 1400, None, None)), &[small], small);
        assert_eq!((placement.width, placement.height), (1280, 720));
        assert_eq!((placement.min_width, placement.min_height), (1024, 700));
    }

    #[test]
    fn min_size_shrinks_on_a_tiny_screen() {
        let tiny = Rect::new(0, 0, 800, 600);
        let placement = resolve(None, &[tiny], tiny);
        assert_eq!((placement.width, placement.height), (800, 600));
        assert_eq!((placement.min_width, placement.min_height), (800, 600));
    }

    #[test]
    fn maximized_is_carried_over() {
        let mut saved = saved(1200, 800, Some(10), Some(10));
        saved.maximized = true;
        assert!(resolve(Some(saved), &[LAPTOP], LAPTOP).maximized);
    }

    #[test]
    fn missing_x_or_y_keeps_the_size_but_centres() {
        for (x, y) in [(Some(10), None), (None, Some(10)), (None, None)] {
            let placement = resolve(Some(saved(1200, 800, x, y)), &[LAPTOP], LAPTOP);
            assert!(placement.center, "{x:?}/{y:?}");
            assert_eq!(placement.x, None);
        }
    }

    #[test]
    fn physical_pixels_convert_to_logical_work_areas() {
        let retina = Rect::new(0, 50, 2880, 1750);
        assert_eq!(to_logical(retina, 2.0), Rect::new(0, 25, 1440, 875));
        assert_eq!(to_logical(retina, 0.0), retina);
        assert_eq!(
            to_logical(Rect::new(-2560, 0, 2560, 1400), 1.0),
            Rect::new(-2560, 0, 2560, 1400)
        );
    }
}
