use crate::{Result, invalid};

pub(crate) fn rows(
    x: &[f32],
    weights: &[f32],
    cols: usize,
    outputs: usize,
    y: &mut [f32],
) -> Result<()> {
    if cols.checked_mul(outputs) != Some(weights.len()) {
        return Err(invalid("Matrix product dimensions differ"));
    }
    multiply(x, weights, cols, outputs, 1, cols, y)
}

pub(crate) fn columns(
    x: &[f32],
    weights: &[f32],
    cols: usize,
    outputs: usize,
    stride: usize,
    y: &mut [f32],
) -> Result<()> {
    if stride < outputs || cols.checked_mul(stride) != Some(weights.len()) {
        return Err(invalid("Matrix product stride differs"));
    }
    multiply(x, weights, cols, outputs, stride, 1, y)
}

pub(crate) fn strided_rows(
    x: &[f32],
    weights: &[f32],
    cols: usize,
    outputs: usize,
    rows_count: usize,
    input_stride: usize,
    output_stride: usize,
    y: &mut [f32],
) -> Result<()> {
    if cols == 0
        || outputs == 0
        || input_stride == 0
        || output_stride < outputs
        || input_stride > isize::MAX as usize
        || output_stride > isize::MAX as usize
        || cols.checked_mul(outputs) != Some(weights.len())
    {
        return Err(invalid("Invalid strided matrix product dimensions"));
    }
    if rows_count == 0 {
        return if x.is_empty() && y.is_empty() {
            Ok(())
        } else {
            Err(invalid("Invalid empty matrix product"))
        };
    }
    let extent =
        |stride: usize, width: usize| (rows_count - 1).checked_mul(stride)?.checked_add(width);
    if extent(input_stride, cols) != Some(x.len())
        || extent(output_stride, outputs) != Some(y.len())
    {
        return Err(invalid("Strided matrix product span differs"));
    }
    if input_stride == cols && output_stride == outputs {
        return rows(x, weights, cols, outputs, y);
    }
    unsafe {
        matrixmultiply::sgemm(
            rows_count,
            cols,
            outputs,
            1.0,
            x.as_ptr(),
            input_stride as isize,
            1,
            weights.as_ptr(),
            1,
            cols as isize,
            0.0,
            y.as_mut_ptr(),
            output_stride as isize,
            1,
        );
    }
    Ok(())
}

fn multiply(
    x: &[f32],
    weights: &[f32],
    cols: usize,
    outputs: usize,
    row_stride: usize,
    col_stride: usize,
    y: &mut [f32],
) -> Result<()> {
    if cols == 0 || outputs == 0 || !x.len().is_multiple_of(cols) {
        return Err(invalid("Invalid matrix product dimensions"));
    }
    let rows = x.len() / cols;
    if rows.checked_mul(outputs) != Some(y.len()) {
        return Err(invalid("Matrix product output dimensions differ"));
    }
    if rows > 0 {
        unsafe {
            matrixmultiply::sgemm(
                rows,
                cols,
                outputs,
                1.0,
                x.as_ptr(),
                cols as isize,
                1,
                weights.as_ptr(),
                row_stride as isize,
                col_stride as isize,
                0.0,
                y.as_mut_ptr(),
                outputs as isize,
                1,
            );
        }
    }
    Ok(())
}
