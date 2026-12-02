//! The scroll of a cut value on the selected row.

/// Where the visible part of a `text_len` characters long value starts after
/// `ticks` ticks, in a column `width` characters wide.
///
/// The start holds for `start_hold` ticks, then the value moves one character
/// per tick until its end shows, holds there for `end_hold` ticks, then jumps
/// back and repeats. A value that fits never moves.
pub fn marquee_offset(
    text_len: usize,
    width: usize,
    ticks: usize,
    start_hold: usize,
    end_hold: usize,
) -> usize {
    let max_offset = text_len.saturating_sub(width);
    if max_offset == 0 {
        return 0;
    }
    let (start_hold, end_hold) = (start_hold.max(1), end_hold.max(1));
    let cycle = start_hold + end_hold + max_offset - 1;
    let tick = ticks % cycle;
    if tick < start_hold {
        0
    } else {
        (tick - start_hold + 1).min(max_offset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_that_fits_never_moves() {
        assert_eq!(marquee_offset(10, 12, 0, 3, 3), 0);
        assert_eq!(marquee_offset(12, 12, 500, 3, 3), 0);
    }

    #[test]
    fn holds_scrolls_one_character_per_tick_holds_and_resets() {
        // 14 characters in 12 columns: two characters to scroll, hold of 3.
        let offsets: Vec<usize> = (0..12)
            .map(|tick| marquee_offset(14, 12, tick, 3, 3))
            .collect();
        assert_eq!(offsets, [0, 0, 0, 1, 2, 2, 2, 0, 0, 0, 1, 2]);
    }

    #[test]
    fn the_start_and_the_end_hold_for_their_own_ticks() {
        let (start, end, max) = (10, 20, 6);
        let cycle = start + end + max - 1;
        let at_start = (0..cycle)
            .filter(|&tick| marquee_offset(12 + max, 12, tick, start, end) == 0)
            .count();
        let at_end = (0..cycle)
            .filter(|&tick| marquee_offset(12 + max, 12, tick, start, end) == max)
            .count();
        assert_eq!((at_start, at_end), (start, end));
    }

    #[test]
    fn a_shorter_start_hold_scrolls_sooner() {
        // 14 characters in 12 columns: start hold of 1, end hold of 3.
        let offsets: Vec<usize> = (0..8)
            .map(|tick| marquee_offset(14, 12, tick, 1, 3))
            .collect();
        assert_eq!(offsets, [0, 1, 2, 2, 2, 0, 1, 2]);
    }
}
