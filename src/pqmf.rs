use crate::{Result, graph::Budget, invalid, tensor::Tensor};

mod streaming;
pub(crate) use streaming::{Analysis, Synthesis};

pub const BANDS: usize = 8;
pub const TAPS: usize = 65;
const DELAY: usize = TAPS / 2;
const LEADING_ROWS: usize = BANDS / 2 - 1;

fn check_taps(taps: &Tensor) -> Result<()> {
    if taps.rows() != BANDS || taps.cols() != TAPS {
        return Err(invalid("PQMF requires eight 65-tap filters"));
    }
    taps.ensure_finite()
}

pub fn analysis(signal: &Tensor, taps: &Tensor, budget: &mut Budget) -> Result<Tensor> {
    Analysis::new(taps, false)?.feed(signal, true, budget)
}

pub fn vocoder_analysis(signal: &Tensor, taps: &Tensor, budget: &mut Budget) -> Result<Tensor> {
    Analysis::new(taps, true)?.feed(signal, true, budget)
}

pub fn synthesis(bands: &Tensor, taps: &Tensor, budget: &mut Budget) -> Result<Tensor> {
    Synthesis::new(taps)?.feed(bands, true, budget)
}
