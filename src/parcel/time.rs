use crate::bits::{ cap, Code, Fault, Limits, Result };
use std::ops::Range;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Window {
    from: i64,
    until: i64,
}

impl Window {
    pub fn new(from: i64, until: i64) -> Result<Self> {
        if from > until {
            return Err(Fault::new(Code::Bounds, 0, "window begins after its exclusive end"));
        }
        Ok(Self { from, until })
    }

    pub fn from(self) -> i64 {
        self.from
    }

    pub fn until(self) -> i64 {
        self.until
    }

    /// The inclusive integer time range the window covers, or `None` when it
    /// spans no instant. A zero-width window is always empty. A non-empty
    /// window ending at the largest signed time covers that value too, since
    /// no instant above it is representable; every other window keeps the
    /// exclusive-end convention.
    pub fn covered(self) -> Option<(i64, i64)> {
        if self.from >= self.until {
            return None;
        }
        if self.until == i64::MAX {
            return Some((self.from, i64::MAX));
        }
        Some((self.from, self.until - 1))
    }

    pub fn is_empty(self) -> bool {
        self.covered().is_none()
    }

    pub fn intersects(self, first: i64, last: i64) -> bool {
        match self.covered() {
            Some((low, high)) => first <= high && low <= last,
            None => false,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Grid {
    start: i64,
    step: u32,
    ticks: u32,
    last: i64,
    exclusive_end: i64,
}

impl Grid {
    pub fn new(start: i64, step: u32, ticks: u32, limits: &Limits, offset: u64) -> Result<Self> {
        if step == 0 || ticks == 0 {
            return Err(Fault::new(Code::Layout, offset, "time grid has zero step or tick count"));
        }
        cap(ticks as usize, limits.ticks, offset, "batch ticks")?;
        // The final instant may sit exactly at the largest signed time even
        // though one more step would leave the representable range. A grid
        // that would place any sample past that value is rejected.
        let span = i128::from(step) * i128::from(ticks - 1);
        let last = i128::from(start) + span;
        if last > i128::from(i64::MAX) {
            return Err(
                Fault::new(Code::Bounds, offset, "batch samples exceed the signed time range")
            );
        }
        let last = last as i64;
        let exclusive_end = i128::from(last) + i128::from(step);
        let exclusive_end = exclusive_end.min(i128::from(i64::MAX)) as i64;
        Ok(Self { start, step, ticks, last, exclusive_end })
    }

    pub fn start(self) -> i64 {
        self.start
    }

    pub fn step(self) -> u32 {
        self.step
    }

    pub fn ticks(self) -> u32 {
        self.ticks
    }

    /// The exclusive batch end, saturated at the largest signed time so
    /// directory and manifest fields stay within i64 for an edge batch.
    pub fn end(self) -> i64 {
        self.exclusive_end
    }

    /// The time of the final sampled tick. Every sample lies in
    /// `start..=last`.
    pub fn last(self) -> i64 {
        self.last
    }

    pub fn at(self, tick: usize) -> Option<i64> {
        if tick >= (self.ticks as usize) {
            return None;
        }
        let value = i128::from(self.start) + i128::from(self.step) * (tick as i128);
        i64::try_from(value).ok()
    }

    fn lower_index(self, time: i64) -> usize {
        if time <= self.start {
            return 0;
        }
        let shift = i128::from(time) - i128::from(self.start);
        let step = i128::from(self.step);
        let next = (shift + step - 1) / step;
        next.min(i128::from(self.ticks)) as usize
    }

    pub fn select(self, window: Window) -> Range<usize> {
        let Some((low, high)) = window.covered() else {
            return 0..0;
        };
        let first = self.lower_index(low);
        let past = if high == i64::MAX {
            self.ticks as usize
        } else {
            self.lower_index(high + 1)
        };
        first..past.max(first)
    }

    pub fn all_ticks(self) -> Range<usize> {
        0..self.ticks as usize
    }
}
