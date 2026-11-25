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

    pub fn is_empty(self) -> bool {
        self.from == self.until
    }

    pub fn intersects(self, from: i64, until: i64) -> bool {
        !self.is_empty() && from < self.until && self.from < until
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Grid {
    start: i64,
    step: u32,
    ticks: u32,
    exclusive_end: i64,
}

impl Grid {
    pub fn new(start: i64, step: u32, ticks: u32, limits: &Limits, offset: u64) -> Result<Self> {
        if step == 0 || ticks == 0 {
            return Err(Fault::new(Code::Layout, offset, "time grid has zero step or tick count"));
        }
        cap(ticks as usize, limits.ticks, offset, "batch ticks")?;
        let exclusive_end = i128::from(start) + i128::from(step) * i128::from(ticks);
        let exclusive_end = i64
            ::try_from(exclusive_end)
            .map_err(|_| Fault::new(Code::Bounds, offset, "batch end exceeds i64"))?;
        Ok(Self { start, step, ticks, exclusive_end })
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

    pub fn end(self) -> i64 {
        self.exclusive_end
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
        self.lower_index(window.from)..self.lower_index(window.until)
    }

    pub fn all_ticks(self) -> Range<usize> {
        0..self.ticks as usize
    }
}
