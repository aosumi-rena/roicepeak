use super::SemanticState;
use crate::{Result, graph::Budget, invalid, sampling::NormalStream};
use serde::Deserialize;

#[derive(Deserialize)]
pub struct SemanticSampling {
    pub top_k: usize,
    pub top_p: f32,
    pub temperature: f32,
    pub repetition_penalty: f32,
    pub min_codes: usize,
    pub max_codes: usize,
    pub seed: u64,
}

pub struct SemanticSample {
    pub codes: Vec<usize>,
    pub ended: bool,
}

impl SemanticSampling {
    pub fn generate(
        &self,
        state: SemanticState<'_>,
        budget: &mut Budget,
    ) -> Result<SemanticSample> {
        self.generate_with_stream(state, budget)
            .map(|(sample, _)| sample)
    }

    pub(in crate::rnni) fn generate_with_stream(
        &self,
        mut state: SemanticState<'_>,
        budget: &mut Budget,
    ) -> Result<(SemanticSample, Option<NormalStream>)> {
        let eos = state.model.eos();
        if self.top_k == 0
            || !(0.0..=1.0).contains(&self.top_p)
            || !self.temperature.is_finite()
            || self.temperature <= 0.0
            || !self.repetition_penalty.is_finite()
            || self.repetition_penalty <= 0.0
            || self.min_codes > self.max_codes
            || self.max_codes == 0
            || self.max_codes > 4096
        {
            return Err(invalid("Invalid semantic sampling settings"));
        }
        let mut seen = vec![false; eos + 1];
        for &code in &state.history {
            seen[code] = true;
        }
        let preceding = state.history.len() - state.prompt;
        if preceding > self.max_codes {
            return Err(invalid("Continuation exceeds the generation limit"));
        }
        let mut seed = self.seed;
        let mut stream = state
            .model
            .sampling
            .as_ref()
            .map(|_| NormalStream::new(seed as u32));
        let mut weights = Vec::new();
        if let Some(rng) = &mut stream {
            let words = 2 * (preceding * eos + preceding.saturating_sub(self.min_codes));
            budget.spend(words, eos + 1)?;
            for _ in 0..words {
                rng.word();
            }
            weights.resize(eos + 1, 0.0);
        }
        let mut output = Vec::new();
        let ended = loop {
            let classes = if preceding + output.len() < self.min_codes {
                eos
            } else {
                eos + 1
            };
            let mut choices: Vec<_> = state.logits()[..classes]
                .iter()
                .enumerate()
                .map(|(id, &score)| {
                    let score = if !seen[id] {
                        score
                    } else if score < 0.0 {
                        score * self.repetition_penalty
                    } else {
                        score / self.repetition_penalty
                    };
                    (id, score)
                })
                .collect();
            choices.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            let (best, max) = choices[0];
            if best == eos && stream.is_none() {
                break true;
            }
            if self.top_p < 1.0 {
                let sum: f64 = choices.iter().map(|c| f64::from(c.1 - max).exp()).sum();
                let mut mass = 0.0;
                let count = choices
                    .iter()
                    .take_while(|c| {
                        mass += f64::from(c.1 - max).exp();
                        mass <= sum * f64::from(self.top_p)
                    })
                    .count();
                choices.truncate(count.max(1));
            }
            if choices.len() > self.top_k {
                let cutoff = choices[self.top_k - 1].1;
                choices.truncate(choices.partition_point(|c| c.1 >= cutoff));
            }
            let mass = |s: f32| (f64::from(s - max) / f64::from(self.temperature)).exp();
            let code = if let Some(rng) = &mut stream {
                budget.spend(2 * classes, 0)?;
                weights[..classes].fill(0.0);
                for (id, score) in choices {
                    weights[id] = ((score - max) / self.temperature.max(1e-5)).exp();
                }
                super::draws::race(rng, &weights[..classes])
            } else {
                let mut draw = uniform(&mut seed) * choices.iter().map(|c| mass(c.1)).sum::<f64>();
                let mut code = choices.last().unwrap().0;
                for (id, score) in choices {
                    draw -= mass(score);
                    if draw < 0.0 {
                        code = id;
                        break;
                    }
                }
                code
            };
            if best == eos || code == eos {
                break true;
            }
            if preceding + output.len() == self.max_codes {
                break false;
            }
            seen[code] = true;
            output.push(code);
            state.advance(code, budget)?;
        };
        Ok((
            SemanticSample {
                codes: output,
                ended,
            },
            stream,
        ))
    }
}

fn uniform(state: &mut u64) -> f64 {
    *state = state.wrapping_add(0x9e3779b97f4a7c15);
    let mut n = *state;
    n = (n ^ (n >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    n = (n ^ (n >> 27)).wrapping_mul(0x94d049bb133111eb);
    ((n ^ (n >> 31)) >> 11) as f64 / (1u64 << 53) as f64
}
