// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! The motion player: layers, fades, crossfades, loops and priorities.

use tsukumoe_core::tmod::PlaybackData;
use tsukumoe_core::tmod::playback::{
    CURVE_FADE_IN, CURVE_FADE_OUT, CurveDef, MotionDef, TARGET_PART_OPACITY,
};

use crate::curve;

/// Most layers a runtime has.
pub const MAX_LAYERS: usize = 16;

/// What a motion may interrupt. A motion does not start while a motion of a
/// higher priority is playing, so an idle motion that restarts by itself
/// never disturbs a normal one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Priority {
    Idle,
    Normal,
    /// Starts whatever else plays, and cuts what the same layer plays.
    Force,
}

const PRIORITIES: [Priority; 3] = [Priority::Idle, Priority::Normal, Priority::Force];

struct Playing {
    motion: usize,
    priority: Priority,
    /// Seconds since the motion started.
    elapsed: f64,
    /// `elapsed` when it was told to fade out (stopped or crossfaded away).
    stopped_at: Option<f64>,
}

#[derive(Default)]
struct Layer {
    current: Option<Playing>,
    /// Older motions fading out under `current`, oldest first.
    fading: Vec<Playing>,
}

#[derive(Default)]
pub struct MotionPlayer {
    layers: Vec<Layer>,
    /// Reusable per-layer `(weighted_value_sum, used_weight)` scratch buffers.
    param_acc: Vec<(f32, f32)>,
    part_acc: Vec<(f32, f32)>,
}

/// 0 to 1 over `span` seconds; 1 when there is no span.
fn ramp(x: f64, span: f32) -> f64 {
    if span > 0.0 {
        (x / f64::from(span)).clamp(0.0, 1.0)
    } else {
        1.0
    }
}

fn fade_in_of(m: &MotionDef, c: &CurveDef) -> f32 {
    if c.flags & CURVE_FADE_IN != 0 {
        c.fade_in
    } else {
        m.fade_in
    }
}

fn fade_out_of(m: &MotionDef, c: &CurveDef) -> f32 {
    if c.flags & CURVE_FADE_OUT != 0 {
        c.fade_out
    } else {
        m.fade_out
    }
}

impl Playing {
    fn is_active(&self, m: &MotionDef) -> bool {
        self.stopped_at.is_none() && (m.looped != 0 || self.elapsed < f64::from(m.duration))
    }

    fn finished(&self, pb: &PlaybackData, m: &MotionDef) -> bool {
        let ended = m.looped == 0 && self.elapsed >= f64::from(m.duration);
        let faded = self.stopped_at.is_some_and(|s| {
            let span = pb
                .motion_curves(m)
                .iter()
                .map(|c| fade_out_of(m, c))
                .fold(m.fade_out, f32::max);
            self.elapsed - s >= f64::from(span)
        });
        ended || faded
    }

    /// The weight of one curve: its fade in, the fade out at the end of a
    /// motion that does not loop, and the fade out after a stop. When both a
    /// natural fade-out and a manual stop overlap, the lower of the two is used
    /// rather than multiplying them (which would double-attenuate).
    fn weight(&self, m: &MotionDef, c: &CurveDef) -> f64 {
        let fade_in = ramp(self.elapsed, fade_in_of(m, c));
        let fade_out_span = fade_out_of(m, c);
        let mut fade_out = 1.0f64;
        if m.looped == 0 {
            fade_out = fade_out.min(ramp(f64::from(m.duration) - self.elapsed, fade_out_span));
        }
        if let Some(s) = self.stopped_at {
            let stop_w = if fade_out_span > 0.0 {
                (1.0 - (self.elapsed - s) / f64::from(fade_out_span)).clamp(0.0, 1.0)
            } else {
                0.0
            };
            fade_out = fade_out.min(stop_w);
        }
        fade_in * fade_out
    }

    fn sample_time(&self, m: &MotionDef) -> f32 {
        let t = if m.looped == 0 {
            self.elapsed
        } else if m.duration > 0.0 {
            self.elapsed % f64::from(m.duration)
        } else {
            0.0
        };
        t as f32
    }

    fn apply(&self, pb: &PlaybackData, work: &mut [f32], parts: &mut [f32], driven: &mut [bool]) {
        let m = &pb.motions[self.motion];
        let time = self.sample_time(m);
        for c in pb.motion_curves(m) {
            let w = self.weight(m, c);
            let value = curve::sample([c.start_time, c.start_value], pb.curve_segments(c), time);
            let slot = if c.target_kind == TARGET_PART_OPACITY {
                driven[c.target as usize] |= w > 0.0;
                &mut parts[c.target as usize]
            } else {
                &mut work[c.target as usize]
            };
            *slot += (value - *slot) * w as f32;
        }
    }

    fn accumulate(
        &self,
        pb: &PlaybackData,
        param_acc: &mut [(f32, f32)],
        part_acc: &mut [(f32, f32)],
    ) {
        let m = &pb.motions[self.motion];
        let time = self.sample_time(m);
        for c in pb.motion_curves(m) {
            let w = self.weight(m, c) as f32;
            if w <= 0.0 {
                continue;
            }
            let value = curve::sample([c.start_time, c.start_value], pb.curve_segments(c), time);
            let slot = if c.target_kind == TARGET_PART_OPACITY {
                &mut part_acc[c.target as usize]
            } else {
                &mut param_acc[c.target as usize]
            };
            let rem = (1.0 - slot.1).max(0.0);
            let take = w.min(rem);
            slot.0 += value * take;
            slot.1 += take;
        }
    }
}

impl MotionPlayer {
    /// Starts motion `motion` on `layer`. `false` when a motion of a higher
    /// priority is playing, in which case nothing changes.
    ///
    /// The motion that the layer was playing fades out as the new one fades
    /// in (a crossfade); a [`Priority::Force`] motion cuts it instead.
    pub fn play(
        &mut self,
        pb: &PlaybackData,
        motion: usize,
        layer: usize,
        priority: Priority,
    ) -> bool {
        let blocked = self.layers.iter().any(|l| {
            l.current
                .as_ref()
                .is_some_and(|p| p.priority > priority && p.is_active(&pb.motions[p.motion]))
        });
        if blocked {
            return false;
        }
        if self.layers.len() <= layer {
            self.layers.resize_with(layer + 1, Layer::default);
        }
        let l = &mut self.layers[layer];
        // Drop already-finished fading entries so repeated `play()` calls
        // without an intervening `update()` cannot grow `fading` unboundedly.
        l.fading.retain(|p| !p.finished(pb, &pb.motions[p.motion]));
        if priority == Priority::Force {
            l.current = None;
            l.fading.clear();
        } else if let Some(mut old) = l.current.take() {
            old.stopped_at.get_or_insert(old.elapsed);
            if !old.finished(pb, &pb.motions[old.motion]) {
                l.fading.push(old);
            }
        }
        l.current = Some(Playing {
            motion,
            priority,
            elapsed: 0.0,
            stopped_at: None,
        });
        true
    }

    /// Fades out what `layer` plays, over each motion's fade out.
    pub fn stop(&mut self, layer: usize) {
        if let Some(p) = self.layers.get_mut(layer).and_then(|l| l.current.as_mut()) {
            p.stopped_at.get_or_insert(p.elapsed);
        }
    }

    /// Fades out motions on every layer.
    pub fn stop_all(&mut self) {
        for layer in 0..self.layers.len() {
            self.stop(layer);
        }
    }

    /// Whether `layer` has a motion that has not been told to stop or ended.
    pub fn is_playing(&self, pb: &PlaybackData, layer: usize) -> bool {
        self.layers
            .get(layer)
            .and_then(|l| l.current.as_ref())
            .is_some_and(|p| p.is_active(&pb.motions[p.motion]))
    }

    /// Advances time by `dt` seconds and blends every motion into `work`
    /// (parameters) and `parts` (opacities, marking `driven`). Lower
    /// priorities go first, then lower layers, then older motions: the later
    /// one has the last word.
    pub fn update(
        &mut self,
        pb: &PlaybackData,
        dt: f64,
        work: &mut [f32],
        parts: &mut [f32],
        driven: &mut [bool],
    ) {
        for l in &mut self.layers {
            for p in l.fading.iter_mut().chain(l.current.iter_mut()) {
                p.elapsed += dt;
            }
        }
        for priority in PRIORITIES {
            for l in &self.layers {
                let Some(layer_priority) = l
                    .current
                    .as_ref()
                    .map(|p| p.priority)
                    .or_else(|| l.fading.last().map(|p| p.priority))
                else {
                    continue;
                };
                if layer_priority != priority {
                    continue;
                }
                if l.fading.is_empty() {
                    if let Some(p) = &l.current {
                        p.apply(pb, work, parts, driven);
                    }
                    continue;
                }
                // Crossfade within one layer: allocate weight budget newest-to-oldest
                // so complementary fade-in + fade-out sum to 1 without dipping toward default.
                self.param_acc.clear();
                self.param_acc.resize(work.len(), (0.0, 0.0));
                self.part_acc.clear();
                self.part_acc.resize(parts.len(), (0.0, 0.0));
                for p in l.current.iter().chain(l.fading.iter().rev()) {
                    p.accumulate(pb, &mut self.param_acc, &mut self.part_acc);
                }
                for (slot, &(acc, used)) in work.iter_mut().zip(&self.param_acc) {
                    if used > 0.0 {
                        *slot = *slot * (1.0 - used) + acc;
                    }
                }
                for ((slot, d), &(acc, used)) in
                    parts.iter_mut().zip(driven.iter_mut()).zip(&self.part_acc)
                {
                    if used > 0.0 {
                        *slot = *slot * (1.0 - used) + acc;
                        *d = true;
                    }
                }
            }
        }
        for l in &mut self.layers {
            l.fading.retain(|p| !p.finished(pb, &pb.motions[p.motion]));
            if l.current
                .as_ref()
                .is_some_and(|p| p.finished(pb, &pb.motions[p.motion]))
            {
                l.current = None;
            }
        }
    }
}
