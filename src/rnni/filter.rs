use super::{Weights, product};
use crate::{Result, graph::Budget, invalid, tensor::Tensor};

pub(super) struct Filter {
    weights: Tensor,
    offsets: Vec<isize>,
    inputs: usize,
    dilation: Option<usize>,
}

impl Filter {
    fn new(weights: Tensor, offsets: Vec<isize>, inputs: usize, dilation: Option<usize>) -> Self {
        Self {
            weights,
            offsets,
            inputs,
            dilation,
        }
    }

    fn apply(&self, x: &Tensor, budget: &mut Budget) -> Result<Tensor> {
        if x.cols() != self.inputs {
            return Err(invalid("Waveform convolution channel mismatch"));
        }
        let width = self.weights.cols();
        let outputs = self.weights.rows();
        let rows = x.rows();
        let tile = rows.min((256 * 1024 / width).clamp(16, 512));
        if let Some(dilation) = self.dilation
            && self.offsets.len() > 1
            && rows >= 64
            && dilation <= rows
        {
            return self.windows(x, dilation, tile * width, budget);
        }
        let plan = crate::graph::FallibleRows::grouped(rows, width * outputs, 32);
        budget.spend(
            rows.saturating_mul(width).saturating_mul(outputs),
            tile * width * plan.chunks() + rows * outputs,
        )?;
        let mut out = Tensor::zeros(rows, outputs)?;
        plan.execute(out.values_mut(), outputs, |first, part| {
            let count = part.len() / outputs;
            if self.offsets == [0] {
                return product::rows(
                    &x.values()[first * width..(first + count) * width],
                    self.weights.values(),
                    width,
                    outputs,
                    part,
                );
            }
            let mut packed = vec![0.0; tile * width];
            for start in (0..count).step_by(tile.max(1)) {
                let n = tile.min(count - start);
                let buffer = &mut packed[..n * width];
                for (j, window) in buffer.chunks_exact_mut(width).enumerate() {
                    for (&offset, dst) in self
                        .offsets
                        .iter()
                        .zip(window.chunks_exact_mut(self.inputs))
                    {
                        let source = (first + start + j)
                            .checked_add_signed(offset)
                            .filter(|&i| i < rows);
                        if let Some(i) = source {
                            dst.copy_from_slice(x.row(i));
                        } else {
                            dst.fill(0.0);
                        }
                    }
                }
                product::rows(
                    buffer,
                    self.weights.values(),
                    width,
                    outputs,
                    &mut part[start * outputs..(start + n) * outputs],
                )?;
            }
            Ok(())
        })?;
        Ok(out)
    }

    fn windows(
        &self,
        x: &Tensor,
        dilation: usize,
        scratch_limit: usize,
        budget: &mut Budget,
    ) -> Result<Tensor> {
        let rows = x.rows();
        let channels = self.inputs;
        let kernel = self.offsets.len();
        let width = self.weights.cols();
        let outputs = self.weights.rows();
        let tile = rows
            .div_ceil(dilation)
            .min(2048)
            .min(scratch_limit / channels - (kernel - 1));
        let scratch_size = (tile + kernel - 1) * channels;
        let plan = crate::graph::FallibleRows::grouped(rows, width * outputs, 32 * dilation);
        budget.spend(
            rows.saturating_mul(width).saturating_mul(outputs),
            scratch_size * plan.chunks() + rows * outputs,
        )?;
        let mut out = Tensor::zeros(rows, outputs)?;
        plan.execute(out.values_mut(), outputs, |first, target| {
            let mut scratch = Vec::new();
            let count = target.len() / outputs;
            for phase in 0..dilation.min(count) {
                let group = (count - phase).div_ceil(dilation);
                for start in (0..group).step_by(tile) {
                    let n = tile.min(group - start);
                    let dest = phase + start * dilation;
                    let begin = (first + dest) as isize - (kernel / 2 * dilation) as isize;
                    let input_rows = n + kernel - 1;
                    let size = input_rows * channels;
                    let input =
                        if dilation == 1 && begin >= 0 && begin as usize + input_rows <= rows {
                            let at = begin as usize * channels;
                            &x.values()[at..at + size]
                        } else {
                            if scratch.is_empty() {
                                scratch.resize(scratch_size, 0.0);
                            }
                            let window = &mut scratch[..size];
                            for (j, row) in window.chunks_exact_mut(channels).enumerate() {
                                let index = begin + (j * dilation) as isize;
                                if (0..rows as isize).contains(&index) {
                                    row.copy_from_slice(x.row(index as usize));
                                } else {
                                    row.fill(0.0);
                                }
                            }
                            window
                        };
                    let offset = dest * outputs;
                    let stride = dilation * outputs;
                    product::strided_rows(
                        input,
                        self.weights.values(),
                        width,
                        outputs,
                        n,
                        channels,
                        stride,
                        &mut target[offset..offset + (n - 1) * stride + outputs],
                    )?;
                }
            }
            Ok(())
        })?;
        Ok(out)
    }
}

pub(super) struct Conv {
    filter: Filter,
    bias: Tensor,
}

impl Conv {
    pub(super) fn read(
        w: &mut Weights<'_>,
        inputs: usize,
        outputs: usize,
        kernel: usize,
        dilation: usize,
    ) -> Result<Self> {
        let weights = w.tensor(outputs, inputs * kernel)?;
        Self::from_parts(weights, w.tensor(1, outputs)?, inputs, kernel, dilation)
    }
    pub(super) fn from_parts(
        weights: Tensor,
        bias: Tensor,
        inputs: usize,
        kernel: usize,
        dilation: usize,
    ) -> Result<Self> {
        if kernel == 0
            || kernel % 2 == 0
            || dilation == 0
            || kernel.checked_mul(inputs) != Some(weights.cols())
            || weights.rows() == 0
            || (bias.rows(), bias.cols()) != (1, weights.rows())
        {
            return Err(invalid("Invalid convolution weights"));
        }
        let offsets = (0..kernel)
            .map(|k| (k as isize - (kernel / 2) as isize) * dilation as isize)
            .collect();
        Ok(Self {
            filter: Filter::new(weights, offsets, inputs, Some(dilation)),
            bias,
        })
    }
    pub(super) fn run(&self, x: &Tensor, budget: &mut Budget) -> Result<Tensor> {
        let mut out = self.filter.apply(x, budget)?;
        add_bias(&mut out, self.bias.values());
        Ok(out)
    }
}

fn add_bias(x: &mut Tensor, bias: &[f32]) {
    for row in x.values_mut().chunks_exact_mut(bias.len()) {
        for (v, &b) in row.iter_mut().zip(bias) {
            *v += b;
        }
    }
}

pub(super) struct Upsample {
    phases: Vec<Filter>,
    bias: Tensor,
}

impl Upsample {
    pub(super) fn read(
        w: &mut Weights<'_>,
        inputs: usize,
        outputs: usize,
        kernel: usize,
        stride: usize,
    ) -> Result<Self> {
        let padding = (kernel - stride) / 2;
        let mut phases = Vec::with_capacity(stride);
        for phase in 0..stride {
            let offsets: Vec<_> = (0..kernel)
                .filter(|&k| (phase + padding) % stride == k % stride)
                .map(|k| (phase as isize + padding as isize - k as isize) / stride as isize)
                .collect();
            let weights = w.tensor(outputs, inputs * offsets.len())?;
            phases.push(Filter::new(weights, offsets, inputs, None));
        }
        Ok(Self {
            phases,
            bias: w.tensor(1, outputs)?,
        })
    }

    pub(super) fn run(&self, x: &Tensor, budget: &mut Budget) -> Result<Tensor> {
        let features = self.bias.cols();
        let stride = self.phases.len();
        let mut out = Tensor::zeros(x.rows() * stride, features)?;
        for (phase, filter) in self.phases.iter().enumerate() {
            let part = filter.apply(x, budget)?;
            for i in 0..x.rows() {
                out.row_mut(i * stride + phase).copy_from_slice(part.row(i));
            }
        }
        add_bias(&mut out, self.bias.values());
        Ok(out)
    }
}
