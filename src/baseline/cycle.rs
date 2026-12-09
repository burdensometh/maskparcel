use super::Geometry;
use crate::bits::{ cap, Code, Fault, Limits, Result };
use crate::mask::Mask;

/// Explicit starting phase of a repeating baseline. The packed mask holds one
/// whole period (period tick rows); consumer tick `t` reads stored row
/// `(t + phase) % period`, preserving every slot inside the tick.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Cycle {
    pub period: u32,
    pub phase: u32,
}

impl Cycle {
    pub fn new(period: u32, phase: u32, limits: &Limits, offset: u64) -> Result<Self> {
        if period == 0 {
            return Err(Fault::new(Code::Layout, offset, "baseline period must be positive"));
        }
        cap(period as usize, limits.ticks, offset, "baseline period")?;
        if phase >= period {
            return Err(
                Fault::new(
                    Code::Layout,
                    offset + 4,
                    "baseline phase must be smaller than its period"
                )
            );
        }
        Ok(Self { period, phase })
    }

    /// Stored row for consumer tick `position`, keeping every intermediate
    /// product inside i128 so arbitrary i64 grids stay overflow free.
    fn row_at(self, position: u64, offset: u64) -> Result<usize> {
        let shifted = u128::from(position)
            .checked_add(u128::from(self.phase))
            .ok_or_else(|| Fault::new(Code::Bounds, offset, "periodic phase arithmetic overflow"))?;
        let row = shifted % u128::from(self.period);
        usize::try_from(row).map_err(|_| Fault::new(Code::Bounds, offset, "phase index exceeds usize"))
    }
}

/// Repeat one stored period over `ticks * width` cells, aligned to the first
/// sampled tick. Slot order inside each tick row is preserved.
pub fn materialize(
    mask: &Mask,
    cycle: Cycle,
    expected: Geometry,
    limits: &Limits,
    origin: u64
) -> Result<Mask> {
    let width = usize::from(expected.width);
    let period_cells = (cycle.period as usize)
        .checked_mul(width)
        .ok_or_else(|| Fault::new(Code::Bounds, origin, "period cell count overflow"))?;
    if mask.len() != period_cells {
        return Err(
            Fault::new(
                Code::Reference,
                origin,
                "periodic baseline mask must hold exactly one period of its group"
            )
        );
    }
    let cells = expected.cells(limits, origin)?;
    let rows = cells / width;
    let mut states = Vec::with_capacity(cells);
    for tick in 0..rows {
        let row = cycle.row_at(tick as u64, origin)?;
        let start = row.checked_mul(width).expect("row times width fits usize");
        states.extend_from_slice(&mask.states()[start..start + width]);
    }
    Ok(Mask::new(states))
}
