use super::{read, speech_budget, write_tensor};
use roicepeak::{
    Error, Result,
    rnni::pitch::{apply_pitch, measured_f0},
    tensor::{MAX_FILE_BYTES, Tensor},
};

fn vector(path: &str) -> Result<Tensor> {
    let x = Tensor::from_rmat(&read(path, MAX_FILE_BYTES)?)?;
    if x.cols() != 1 {
        return Err(Error("Expected a column vector".into()));
    }
    Ok(x)
}

fn rate(value: &str) -> Result<u32> {
    value
        .parse()
        .map_err(|_| Error("Invalid sample rate".into()))
}

pub(super) fn execute(args: &[String]) -> Result<bool> {
    match args {
        [cmd, sr, pcm, output] if cmd == "measure-pitch" => {
            let hz = measured_f0(vector(pcm)?.values(), rate(sr)?, &mut speech_budget())?;
            write_tensor(output, &Tensor::new(hz.len(), 1, hz)?)?;
        }
        [cmd, sr, pcm, hz, cents, output] if cmd == "apply-pitch" => {
            let mut samples = vector(pcm)?.values().to_vec();
            apply_pitch(
                &mut samples,
                rate(sr)?,
                vector(hz)?.values(),
                vector(cents)?.values(),
                &mut speech_budget(),
            )?;
            write_tensor(output, &Tensor::new(samples.len(), 1, samples)?)?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}
