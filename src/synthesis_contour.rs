use super::{Edits, Parameters, PreparedQuery, Synthesizer};
use crate::{
    Result,
    graph::Budget,
    invalid,
    rnni::{IntonationPlan, apply_native_contour},
    tensor::Tensor,
};
use std::ops::Range;

struct Site {
    frames: Range<usize>,
    target: [f32; 3],
}

pub(super) struct Contours {
    language: &'static str,
    strength: f32,
    sites: Vec<Site>,
    first: usize,
    pending: Vec<f32>,
    delivered: Vec<f32>,
    pub neutral_pitch: Option<Tensor>,
}

impl Contours {
    pub(super) fn new(plan: &IntonationPlan, controls: &Tensor, first: usize) -> Result<Self> {
        let mut offsets = Vec::with_capacity(controls.rows() + 1);
        offsets.push(0usize);
        for row in controls.values().chunks_exact(3) {
            let end = offsets
                .last()
                .unwrap()
                .checked_add(row[2] as usize)
                .ok_or_else(|| invalid("Contour frame overflow"))?;
            offsets.push(end);
        }
        let mut sites = Vec::with_capacity(plan.sites.len());
        for site in &plan.sites {
            let begin = *offsets
                .get(site.phones.start)
                .ok_or_else(|| invalid("Contour starts outside the utterance"))?;
            let end = *offsets
                .get(site.phones.end)
                .ok_or_else(|| invalid("Contour ends outside the utterance"))?;
            if begin < end {
                sites.push(Site {
                    frames: begin..end,
                    target: site.knots_st,
                });
            }
        }
        Ok(Self {
            language: plan.language,
            strength: plan.strength,
            sites,
            first,
            pending: Vec::new(),
            delivered: Vec::new(),
            neutral_pitch: None,
        })
    }

    pub(super) fn seek_start(&self) -> usize {
        let next = self.sites.partition_point(|s| s.frames.end <= self.first);
        self.sites
            .get(next)
            .map_or(self.first, |s| s.frames.start.min(self.first))
    }

    fn apply(&self, physical: &mut Tensor, first: usize) -> Result<()> {
        let end = first + physical.rows();
        let begin = self.sites.partition_point(|s| s.frames.end <= first);
        for site in self.sites[begin..]
            .iter()
            .take_while(|s| s.frames.start < end)
        {
            if site.frames.start < first || site.frames.end > end {
                return Err(invalid("Incomplete intonation contour"));
            }
            let data = &mut physical.values_mut()
                [(site.frames.start - first) * 72..(site.frames.end - first) * 72];
            let mut cents = Vec::new();
            if let Some(neutral) = &self.neutral_pitch {
                let reference = neutral.values().get(site.frames.clone()).ok_or_else(|| {
                    invalid("Reference pitch length differs from acoustic frames")
                })?;
                cents.reserve(reference.len());
                for (row, &hz) in data.chunks_exact_mut(72).zip(reference) {
                    let delta = if row[0] > 0.5 && hz > 40.0 && row[1] > 40.0 {
                        let shift = (1200.0 * (f64::from(row[1]) / f64::from(hz)).log2()) as f32;
                        row[1] = hz;
                        shift
                    } else {
                        0.0
                    };
                    cents.push(delta);
                }
            }
            apply_native_contour(
                data,
                site.target,
                self.language,
                self.strength,
                (!cents.is_empty()).then_some(cents.as_slice()),
            )?;
        }
        Ok(())
    }

    pub(super) fn apply_full(&self, physical: &mut Tensor) -> Result<()> {
        self.apply(physical, self.first)
    }

    pub(super) fn push(
        &mut self,
        physical: &Tensor,
        end: bool,
        budget: &mut Budget,
    ) -> Result<Option<Tensor>> {
        self.pending.extend_from_slice(physical.values());
        let first = self.first + self.delivered.len();
        let stop = first + self.pending.len() / 72;
        let next = self.sites.partition_point(|s| s.frames.end <= stop);
        let ready = self
            .sites
            .get(next)
            .map_or(stop, |s| s.frames.start.min(stop));
        if ready < first || (end && ready != stop) {
            return Err(invalid("Partial intonation contour at boundary"));
        }
        if first == ready && !end {
            return Ok(None);
        }
        let n = ready - first;
        budget.spend(0, n * 72)?;
        let rest = self.pending.split_off(n * 72);
        let mut packet = Tensor::new(n, 72, std::mem::replace(&mut self.pending, rest))?;
        self.apply(&mut packet, first)?;
        self.delivered
            .extend(packet.values().chunks_exact(72).map(|row| row[1]));
        Ok(Some(packet))
    }

    pub(super) fn restore_streamed(&self, physical: &mut Tensor) -> Result<()> {
        if !self.pending.is_empty() || self.delivered.len() != physical.rows() {
            return Err(invalid(
                "Intonation stream length differs from acoustic frames",
            ));
        }
        for (row, &hz) in physical
            .values_mut()
            .chunks_exact_mut(72)
            .zip(&self.delivered)
        {
            row[1] = hz;
        }
        Ok(())
    }
}

impl Synthesizer {
    pub(super) fn neutral_pitch_controls(
        &self,
        prepared: &PreparedQuery,
        params: &Parameters,
        edits: &Edits,
        controls: &Tensor,
    ) -> Result<Option<Tensor>> {
        if edits.pitch.is_empty()
            && edits.intonation_delta.is_empty()
            && params.pitch == 0.0
            && edits.scalar_layers.is_none_or(|s| {
                s.narrator.pitch == 0.0 && s.block.pitch == 0.0 && s.project.pitch == 0.0
            })
        {
            return Ok(None);
        }
        let mut neutral_edits = edits.clone();
        neutral_edits.pitch.clear();
        neutral_edits.intonation_delta.clear();
        if let Some(layers) = &mut neutral_edits.scalar_layers {
            layers.block.pitch = 0.0;
            layers.project.pitch = 0.0;
            layers.narrator.pitch = 0.0;
        }
        let neutral = self
            .prepared_controls_impl(
                prepared,
                &Parameters {
                    pitch: 0.0,
                    ..params.clone()
                },
                &neutral_edits,
            )?
            .values;
        Ok((neutral != *controls).then_some(neutral))
    }
}
