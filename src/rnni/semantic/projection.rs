use super::Weights;
use crate::{
    Result,
    graph::{Affine, Budget, FallibleRows},
    invalid,
    tensor::{Tensor, checked_elements, product},
};
use half::{f16, slice::HalfFloatSliceExt};

const TILE: usize = 64;
const MAX_BATCH_ELEMENTS: usize = 1024 * 1024;

pub(super) enum Projection {
    Float(Affine),
    Half(HalfProjection),
}

pub(super) struct HalfProjection {
    inputs: usize,
    outputs: usize,
    weights: Vec<f16>,
    bias: Option<Tensor>,
}

impl Weights<'_> {
    pub(super) fn projection(
        &mut self,
        inputs: usize,
        outputs: usize,
        bias: bool,
    ) -> Result<Projection> {
        if !accelerated() {
            let matrix = self.half_tensor(outputs, inputs)?;
            let bias = bias.then(|| self.half_tensor(1, outputs)).transpose()?;
            return Ok(Projection::Float(Affine::new(
                matrix,
                bias.map(|t| t.values().to_vec()),
            )?));
        }
        let size = checked_elements(outputs, inputs)?;
        let (bytes, rest) = self
            .0
            .split_at_checked(size * 2)
            .ok_or_else(|| invalid("Incomplete semantic projection"))?;
        self.0 = rest;
        let mut weights = vec![f16::ZERO; size];
        for first in (0..outputs).step_by(TILE) {
            let width = TILE.min(outputs - first);
            let panel = &mut weights[first * inputs..(first + width) * inputs];
            pack_panel(
                &bytes[first * inputs * 2..(first + width) * inputs * 2],
                inputs,
                width,
                panel,
            )?;
        }
        let bias = bias.then(|| self.half_tensor(1, outputs)).transpose()?;
        Ok(Projection::Half(HalfProjection {
            inputs,
            outputs,
            weights,
            bias,
        }))
    }
}

impl Projection {
    pub(super) fn estimated_bytes(&self) -> usize {
        match self {
            Self::Float(matrix) => matrix.estimated_bytes(),
            Self::Half(matrix) => crate::memory::values(&matrix.weights).saturating_add(
                crate::memory::optional(&matrix.bias, Tensor::estimated_bytes),
            ),
        }
    }

    pub(super) fn run(&self, x: &Tensor, budget: &mut Budget) -> Result<Tensor> {
        match self {
            Self::Float(m) => m.run_batched(x, budget),
            Self::Half(m) => m.run(x, budget),
        }
    }
}

impl HalfProjection {
    fn run(&self, x: &Tensor, budget: &mut Budget) -> Result<Tensor> {
        if x.cols() != self.inputs {
            return Err(invalid("Semantic projection dimensions differ"));
        }
        let rows = x.rows();
        budget.spend(rows.saturating_mul(self.weights.len()), rows * self.outputs)?;
        let mut out = Tensor::zeros(rows, self.outputs)?;
        if rows >= 4 {
            let batch_rows = (MAX_BATCH_ELEMENTS / self.outputs.next_multiple_of(TILE)).max(1);
            for (x, y) in x
                .values()
                .chunks(batch_rows * self.inputs)
                .zip(out.values_mut().chunks_mut(batch_rows * self.outputs))
            {
                self.batch(x, y, budget)?;
            }
        } else {
            for (row, y) in x
                .values()
                .chunks_exact(self.inputs)
                .zip(out.values_mut().chunks_exact_mut(self.outputs))
            {
                for (first, panel) in y.chunks_mut(TILE).enumerate() {
                    let start = first * TILE * self.inputs;
                    panel_product(
                        &self.weights[start..start + panel.len() * self.inputs],
                        row,
                        panel,
                    );
                }
            }
        }
        if let Some(bias) = &self.bias {
            for row in out.values_mut().chunks_exact_mut(self.outputs) {
                for (y, b) in row.iter_mut().zip(bias.values()) {
                    *y += b;
                }
            }
        }
        Ok(out)
    }

    fn batch(&self, input: &[f32], output: &mut [f32], budget: &mut Budget) -> Result<()> {
        let rows = input.len() / self.inputs;
        let width = self.outputs.min(TILE);
        let tiles = self.outputs.div_ceil(width);
        let plan = FallibleRows::grouped(tiles, rows * self.inputs * width, 1);
        let tile_size = rows * width;
        budget.spend(0, tiles * tile_size + plan.chunks() * self.inputs * width)?;
        let mut panels = vec![0.0; tiles * tile_size];
        plan.execute(&mut panels, tile_size, |first, part| {
            let mut matrix = vec![0.0; self.inputs * width];
            for (offset, tile) in part.chunks_exact_mut(tile_size).enumerate() {
                let col = (first + offset) * width;
                let count = width.min(self.outputs - col);
                let start = col * self.inputs;
                let matrix = &mut matrix[..count * self.inputs];
                self.weights[start..start + matrix.len()].convert_to_f32_slice(matrix);
                product::columns(
                    input,
                    matrix,
                    self.inputs,
                    count,
                    count,
                    &mut tile[..rows * count],
                )?;
            }
            Ok(())
        })?;
        for (i, tile) in panels.chunks_exact(tile_size).enumerate() {
            let column = i * width;
            let count = width.min(self.outputs - column);
            for (y, row) in output
                .chunks_exact_mut(self.outputs)
                .zip(tile[..rows * count].chunks_exact(count))
            {
                y[column..column + count].copy_from_slice(row);
            }
        }
        Ok(())
    }
}

fn pack_panel(bytes: &[u8], inputs: usize, width: usize, panel: &mut [f16]) -> Result<()> {
    debug_assert_eq!(bytes.len(), panel.len() * 2);
    debug_assert_eq!(panel.len(), width * inputs);
    if width.is_multiple_of(8) && inputs.is_multiple_of(8) {
        let mut maximum_exponent = 0u16;
        for column in (0..width).step_by(8) {
            for off in (0..inputs).step_by(8) {
                let block: [[f16; 8]; 8] = std::array::from_fn(|r| {
                    let start = ((column + r) * inputs + off) * 2;
                    let source = &bytes[start..start + 16];
                    std::array::from_fn(|k| {
                        let word = u16::from_le_bytes([source[k * 2], source[k * 2 + 1]]);
                        maximum_exponent = maximum_exponent.max(word & 0x7c00);
                        f16::from_bits(word)
                    })
                });
                for k in 0..8 {
                    let start = (off + k) * width + column;
                    let row: [f16; 8] = std::array::from_fn(|r| block[r][k]);
                    panel[start..start + 8].copy_from_slice(&row);
                }
            }
        }
        if maximum_exponent == 0x7c00 {
            return Err(invalid("Nonfinite semantic projection"));
        }
        return Ok(());
    }
    for (column, row) in bytes.chunks_exact(inputs * 2).enumerate() {
        for (dst, bytes) in panel[column..]
            .iter_mut()
            .step_by(width)
            .zip(row.chunks_exact(2))
        {
            let value = f16::from_le_bytes([bytes[0], bytes[1]]);
            if !value.is_finite() {
                return Err(invalid("Nonfinite semantic projection"));
            }
            *dst = value;
        }
    }
    Ok(())
}

fn accelerated() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        std::arch::is_x86_feature_detected!("f16c") && std::arch::is_x86_feature_detected!("fma")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

fn panel_product(weights: &[f16], input: &[f32], out: &mut [f32]) {
    #[cfg(target_arch = "x86_64")]
    if out.len() == TILE && accelerated() {
        unsafe { wide_panel(weights, input, out) };
        return;
    }
    for (w, &x) in weights.chunks_exact(out.len()).zip(input) {
        for (s, &a) in out.iter_mut().zip(w) {
            *s = a.to_f32().mul_add(x, *s);
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx,f16c,fma")]
unsafe fn wide_panel(weights: &[f16], input: &[f32], out: &mut [f32]) {
    use std::arch::x86_64::*;
    let mut sum = [_mm256_setzero_ps(); TILE / 8];
    for (w, &x) in weights.chunks_exact(TILE).zip(input) {
        let x = _mm256_set1_ps(x);
        for (s, group) in sum.iter_mut().zip(w.chunks_exact(8)) {
            let bits = unsafe { _mm_loadu_si128(group.as_ptr().cast()) };
            *s = _mm256_fmadd_ps(_mm256_cvtph_ps(bits), x, *s);
        }
    }
    for (s, group) in sum.into_iter().zip(out.chunks_exact_mut(8)) {
        unsafe { _mm256_storeu_ps(group.as_mut_ptr(), s) };
    }
}
