//! The timeline panel's data operations, apart from drawing so they can be unit tested:
//! the rows the track list shows, the items on them (keys, camera cuts, sections, events),
//! moving and deleting items, adding keys, playback, and the time ↔ pixel mapping with its
//! ruler steps. See [`super::sequence_ui`] for the panel.

use std::collections::BTreeSet;

use ember_runtime::core::sequence::{Curve, Interp, Sequence, Track, TrackKind};

/// Height of a track or channel row (points).
pub const ROW_HEIGHT: f32 = 22.0;
/// Height of the time ruler (points).
pub const RULER_HEIGHT: f32 = 26.0;
/// Fewest and most points per second of the timeline zoom.
pub const ZOOM_RANGE: std::ops::RangeInclusive<f32> = 4.0..=4000.0;

/// Something on the timeline that has a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Item {
    /// Key `index` of curve `channel` of track `track`.
    Key {
        /// Track index.
        track: usize,
        /// Channel (curve) index within the track.
        channel: usize,
        /// Key index within the curve.
        index: usize,
    },
    /// A camera cut.
    Cut {
        /// Track index.
        track: usize,
        /// Cut index.
        index: usize,
    },
    /// An animation or audio section.
    Section {
        /// Track index.
        track: usize,
        /// Section index.
        index: usize,
    },
    /// An event key.
    Event {
        /// Track index.
        track: usize,
        /// Event index.
        index: usize,
    },
}

impl Item {
    /// The item's track.
    #[must_use]
    pub fn track(self) -> usize {
        match self {
            Item::Key { track, .. }
            | Item::Cut { track, .. }
            | Item::Section { track, .. }
            | Item::Event { track, .. } => track,
        }
    }
}

/// A row of the track list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    /// A track (keys of all its channels shown merged when it has several).
    Track(usize),
    /// One channel of an expanded track.
    Channel(usize, usize),
}

/// The curves of a track (none for tracks without keys).
#[must_use]
pub fn curves(track: &Track) -> Vec<&Curve> {
    match &track.kind {
        TrackKind::Transform(t) => t.channels().into_iter().map(|(_, c)| c).collect(),
        TrackKind::Property(p) => p.channels.iter().collect(),
        _ => Vec::new(),
    }
}

/// Curve `channel` of track `track`, mutable.
pub fn curve_mut(seq: &mut Sequence, track: usize, channel: usize) -> Option<&mut Curve> {
    match &mut seq.tracks.get_mut(track)?.kind {
        TrackKind::Transform(t) => t.channels_mut().into_iter().nth(channel),
        TrackKind::Property(p) => p.channels.get_mut(channel),
        _ => None,
    }
}

/// Curve `channel` of track `track`.
#[must_use]
pub fn curve(seq: &Sequence, track: usize, channel: usize) -> Option<&Curve> {
    curves(seq.tracks.get(track)?).get(channel).copied()
}

/// The channel names of a track: `Position X` … for transforms, the field's components
/// (`R G B A` for colours, `X Y Z W` otherwise) for properties.
#[must_use]
pub fn channel_labels(track: &Track) -> Vec<String> {
    match &track.kind {
        TrackKind::Transform(t) => t.channels().iter().map(|(l, _)| (*l).to_string()).collect(),
        TrackKind::Property(p) => {
            if p.channels.len() == 1 {
                return vec![p.field.clone()];
            }
            let colour =
                p.field.contains("color") || p.field.contains("colour") || p.field.contains("tint");
            let names = if colour {
                ["R", "G", "B", "A"]
            } else {
                ["X", "Y", "Z", "W"]
            };
            (0..p.channels.len())
                .map(|i| format!("{} {}", p.field, names.get(i).unwrap_or(&"?")))
                .collect()
        }
        _ => Vec::new(),
    }
}

/// Whether the track has channels to expand (keyed tracks with more than one curve).
#[must_use]
pub fn expandable(track: &Track) -> bool {
    curves(track).len() > 1
}

/// The rows of the track list: every track, followed by its channels when expanded.
#[must_use]
pub fn rows(seq: &Sequence, expanded: &BTreeSet<usize>) -> Vec<Row> {
    let mut out = Vec::new();
    for (i, t) in seq.tracks.iter().enumerate() {
        out.push(Row::Track(i));
        if expanded.contains(&i) && expandable(t) {
            for c in 0..curves(t).len() {
                out.push(Row::Channel(i, c));
            }
        }
    }
    out
}

/// The time of an item, `None` when it does not exist.
#[must_use]
pub fn item_time(seq: &Sequence, item: Item) -> Option<f32> {
    match item {
        Item::Key {
            track,
            channel,
            index,
        } => curve(seq, track, channel)?.keys.get(index).map(|k| k.time),
        Item::Cut { track, index } => match &seq.tracks.get(track)?.kind {
            TrackKind::CameraCuts(c) => c.cuts.get(index).map(|c| c.start),
            _ => None,
        },
        Item::Section { track, index } => match &seq.tracks.get(track)?.kind {
            TrackKind::Animation(a) => a.sections.get(index).map(|s| s.start),
            TrackKind::Audio(a) => a.sections.get(index).map(|s| s.start),
            _ => None,
        },
        Item::Event { track, index } => match &seq.tracks.get(track)?.kind {
            TrackKind::Event(e) => e.keys.get(index).map(|k| k.time),
            _ => None,
        },
    }
}

/// Every item of a row, with its time.
#[must_use]
pub fn row_items(seq: &Sequence, row: Row) -> Vec<(Item, f32)> {
    let mut out = Vec::new();
    match row {
        Row::Channel(track, channel) => {
            if let Some(c) = curve(seq, track, channel) {
                for (index, k) in c.keys.iter().enumerate() {
                    out.push((
                        Item::Key {
                            track,
                            channel,
                            index,
                        },
                        k.time,
                    ));
                }
            }
        }
        Row::Track(track) => {
            let Some(t) = seq.tracks.get(track) else {
                return out;
            };
            match &t.kind {
                TrackKind::Transform(_) | TrackKind::Property(_) => {
                    for (channel, c) in curves(t).iter().enumerate() {
                        for (index, k) in c.keys.iter().enumerate() {
                            out.push((
                                Item::Key {
                                    track,
                                    channel,
                                    index,
                                },
                                k.time,
                            ));
                        }
                    }
                }
                TrackKind::CameraCuts(c) => {
                    for (index, cut) in c.cuts.iter().enumerate() {
                        out.push((Item::Cut { track, index }, cut.start));
                    }
                }
                TrackKind::Animation(a) => {
                    for (index, s) in a.sections.iter().enumerate() {
                        out.push((Item::Section { track, index }, s.start));
                    }
                }
                TrackKind::Audio(a) => {
                    for (index, s) in a.sections.iter().enumerate() {
                        out.push((Item::Section { track, index }, s.start));
                    }
                }
                TrackKind::Event(e) => {
                    for (index, k) in e.keys.iter().enumerate() {
                        out.push((Item::Event { track, index }, k.time));
                    }
                }
            }
        }
    }
    out
}

/// The items of `row` at `time` (within half a frame `tolerance`): a merged key of a
/// track row selects the keys of all its channels at that time.
#[must_use]
pub fn items_at(seq: &Sequence, row: Row, time: f32, tolerance: f32) -> Vec<Item> {
    let items = row_items(seq, row);
    let Some(best) = items
        .iter()
        .map(|(_, t)| *t)
        .filter(|t| (t - time).abs() <= tolerance)
        .min_by(|a, b| (a - time).abs().total_cmp(&(b - time).abs()))
    else {
        return Vec::new();
    };
    items
        .into_iter()
        .filter(|(_, t)| (t - best).abs() < 1.0e-4)
        .map(|(i, _)| i)
        .collect()
}

/// The distinct key times of a row (merged keys of a track draw once).
#[must_use]
pub fn row_times(seq: &Sequence, row: Row) -> Vec<f32> {
    let mut times: Vec<f32> = row_items(seq, row).into_iter().map(|(_, t)| t).collect();
    times.sort_by(f32::total_cmp);
    times.dedup_by(|a, b| (*a - *b).abs() < 1.0e-4);
    times
}

fn set_item_time(seq: &mut Sequence, item: Item, time: f32) -> Option<Item> {
    match item {
        Item::Key {
            track,
            channel,
            index,
        } => {
            let c = curve_mut(seq, track, channel)?;
            let index = c.move_key(index, time)?;
            Some(Item::Key {
                track,
                channel,
                index,
            })
        }
        Item::Cut { track, index } => {
            let TrackKind::CameraCuts(c) = &mut seq.tracks.get_mut(track)?.kind else {
                return None;
            };
            c.cuts.get_mut(index)?.start = time;
            Some(item)
        }
        Item::Section { track, index } => match &mut seq.tracks.get_mut(track)?.kind {
            TrackKind::Animation(a) => {
                let s = a.sections.get_mut(index)?;
                let length = (s.end - s.start).max(0.0);
                s.start = time;
                s.end = time + length;
                Some(item)
            }
            TrackKind::Audio(a) => {
                a.sections.get_mut(index)?.start = time;
                Some(item)
            }
            _ => None,
        },
        Item::Event { track, index } => {
            let TrackKind::Event(e) = &mut seq.tracks.get_mut(track)?.kind else {
                return None;
            };
            e.keys.get_mut(index)?.time = time;
            Some(item)
        }
    }
}

/// `base` with `items` (and their times in `base`) moved by `delta` seconds, snapped to
/// frames when `snap`, kept inside the sequence. Keys moved onto another key replace it.
/// Returns the new sequence and where the items are now. Lists (cuts, sections, events)
/// are not re-sorted here, so indices stay valid during a drag; writing sorts them.
#[must_use]
pub fn moved(
    base: &Sequence,
    items: &[(Item, f32)],
    delta: f32,
    snap: bool,
) -> (Sequence, Vec<Item>) {
    let mut seq = base.clone();
    let mut out = Vec::with_capacity(items.len());
    // Keys of one curve move one by one; moving the later keys first in the direction of
    // the move keeps the earlier indices valid.
    let mut order: Vec<(Item, f32)> = items.to_vec();
    if delta > 0.0 {
        order.sort_by(|a, b| b.1.total_cmp(&a.1));
    } else {
        order.sort_by(|a, b| a.1.total_cmp(&b.1));
    }
    for (item, t0) in order {
        let mut t = (t0 + delta).clamp(0.0, seq.duration);
        if snap {
            t = seq.snap(t);
        }
        if let Some(now) = set_item_time(&mut seq, item, t) {
            out.push(now);
        }
    }
    (seq, out)
}

/// Deletes `items` from `seq`. Returns how many were deleted.
pub fn delete(seq: &mut Sequence, items: &[Item]) -> usize {
    let mut sorted: Vec<Item> = items.to_vec();
    sorted.sort();
    sorted.dedup();
    let mut n = 0;
    // Highest indices first so the others stay valid.
    for item in sorted.into_iter().rev() {
        let gone = match item {
            Item::Key {
                track,
                channel,
                index,
            } => curve_mut(seq, track, channel)
                .filter(|c| index < c.keys.len())
                .map(|c| c.keys.remove(index))
                .is_some(),
            Item::Cut { track, index } => match seq.tracks.get_mut(track).map(|t| &mut t.kind) {
                Some(TrackKind::CameraCuts(c)) if index < c.cuts.len() => {
                    c.cuts.remove(index);
                    true
                }
                _ => false,
            },
            Item::Section { track, index } => {
                match seq.tracks.get_mut(track).map(|t| &mut t.kind) {
                    Some(TrackKind::Animation(a)) if index < a.sections.len() => {
                        a.sections.remove(index);
                        true
                    }
                    Some(TrackKind::Audio(a)) if index < a.sections.len() => {
                        a.sections.remove(index);
                        true
                    }
                    _ => false,
                }
            }
            Item::Event { track, index } => match seq.tracks.get_mut(track).map(|t| &mut t.kind) {
                Some(TrackKind::Event(e)) if index < e.keys.len() => {
                    e.keys.remove(index);
                    true
                }
                _ => false,
            },
        };
        n += usize::from(gone);
    }
    n
}

/// Adds keys at `time` holding the curves' current values: on one channel, or on every
/// channel of a track row (an empty curve gets `fallback(channel)`: the timeline passes the
/// scene's current value, so a first key on a scale channel does not shrink the object to
/// nothing). Returns the keys added.
pub fn add_keys(
    seq: &mut Sequence,
    row: Row,
    time: f32,
    fallback: &dyn Fn(usize) -> f32,
) -> Vec<Item> {
    let time = seq.snap(time);
    let (track, channels): (usize, Vec<usize>) = match row {
        Row::Channel(t, c) => (t, vec![c]),
        Row::Track(t) => (
            t,
            (0..seq.tracks.get(t).map_or(0, |t| curves(t).len())).collect(),
        ),
    };
    let mut out = Vec::new();
    for channel in channels {
        let Some(c) = curve_mut(seq, track, channel) else {
            continue;
        };
        let value = c.sample(time).unwrap_or_else(|| fallback(channel));
        let interp = c
            .keys
            .iter()
            .rev()
            .find(|k| k.time <= time)
            .or(c.keys.first())
            .map_or(Interp::Ease, |k| k.interp);
        let index = c.set_key(time, value, interp);
        out.push(Item::Key {
            track,
            channel,
            index,
        });
    }
    out
}

/// Removes track `index`; selection and expansion indices after it shift up.
pub fn remove_track(seq: &mut Sequence, index: usize, expanded: &mut BTreeSet<usize>) {
    if index >= seq.tracks.len() {
        return;
    }
    seq.tracks.remove(index);
    *expanded = expanded
        .iter()
        .filter(|&&i| i != index)
        .map(|&i| if i > index { i - 1 } else { i })
        .collect();
}

/// Moves track `index` one place up (`up`) or down. Returns its new index.
pub fn move_track(seq: &mut Sequence, index: usize, up: bool) -> usize {
    let other = if up {
        index.checked_sub(1)
    } else {
        Some(index + 1).filter(|&j| j < seq.tracks.len())
    };
    match other {
        Some(j) if index < seq.tracks.len() => {
            seq.tracks.swap(index, j);
            j
        }
        _ => index,
    }
}

/// Advances playback from `time` by `dt` (seconds): inside the loop range when `looping`,
/// else up to the end. Returns the new time and whether it still plays.
#[must_use]
pub fn advance(seq: &Sequence, time: f32, dt: f32, looping: bool) -> (f32, bool) {
    let dt = if dt.is_finite() { dt.max(0.0) } else { 0.0 };
    let t = time + dt;
    if looping {
        let (a, b) = (seq.loop_start_time(), seq.loop_end_time());
        if b - a <= 1.0e-4 {
            return (a, true);
        }
        if t >= b || t < a {
            return (a + (t - a).rem_euclid(b - a), true);
        }
        (t, true)
    } else if t >= seq.duration {
        (seq.duration, false)
    } else {
        (t, true)
    }
}

/// Seconds between ruler labels at `zoom` points per second: the first of 1, 2, 5 × 10ⁿ
/// that leaves at least 64 points between labels.
#[must_use]
pub fn ruler_step(zoom: f32) -> f32 {
    // Each decade from its own power of ten, so the steps are the nearest floats to
    // 0.1, 1, 10 (a running product drifts to 1.0000001).
    for e in -3..=8 {
        let decade = 10f32.powi(e);
        for m in [1.0, 2.0, 5.0] {
            if decade * m * zoom >= 64.0 {
                return decade * m;
            }
        }
    }
    1.0e9
}

/// The time under screen x `x` of a lane starting at `left` (`scroll` seconds at its left
/// edge, `zoom` points per second).
#[must_use]
pub fn time_at(x: f32, left: f32, scroll: f32, zoom: f32) -> f32 {
    scroll + (x - left) / zoom.max(1.0e-3)
}

/// The screen x of `time` in a lane starting at `left`.
#[must_use]
pub fn x_of(time: f32, left: f32, scroll: f32, zoom: f32) -> f32 {
    left + (time - scroll) * zoom
}

/// The zoom and scroll that fit the whole sequence into `width` points.
#[must_use]
pub fn fit(seq: &Sequence, width: f32) -> (f32, f32) {
    let zoom = ((width - 24.0).max(40.0) / seq.duration.max(0.01))
        .clamp(*ZOOM_RANGE.start(), *ZOOM_RANGE.end());
    (zoom, -8.0 / zoom)
}

/// `x` seconds as `1.25 s` with the frame number at `fps`.
#[must_use]
pub fn time_label(t: f32, fps: f32) -> String {
    let frame = (t * fps.max(1.0)).round() as i64;
    format!("{t:.2} s · f{frame}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::sequence::{
        CameraCut, CameraCutTrack, EventKey, EventTrack, PropertyTrack, TransformTrack,
    };

    fn seq() -> Sequence {
        let mut tr = TransformTrack::default();
        tr.position[0].set_key(0.0, 0.0, Interp::Linear);
        tr.position[0].set_key(2.0, 4.0, Interp::Linear);
        tr.position[1].set_key(2.0, 1.0, Interp::Linear);
        Sequence {
            tracks: vec![
                Track {
                    name: "Box".into(),
                    target: "Box".into(),
                    kind: TrackKind::Transform(tr),
                    ..Track::default()
                },
                Track {
                    target: "Lamp".into(),
                    kind: TrackKind::Property(PropertyTrack {
                        component: "point_light".into(),
                        field: "color".into(),
                        channels: vec![Curve::default(); 3],
                    }),
                    ..Track::default()
                },
                Track {
                    kind: TrackKind::CameraCuts(CameraCutTrack {
                        cuts: vec![CameraCut {
                            start: 1.0,
                            camera: "Cam".into(),
                            blend: 0.0,
                        }],
                    }),
                    ..Track::default()
                },
                Track {
                    kind: TrackKind::Event(EventTrack {
                        keys: vec![EventKey {
                            time: 3.0,
                            name: "boom".into(),
                            ..EventKey::default()
                        }],
                    }),
                    ..Track::default()
                },
            ],
            ..Sequence::default()
        }
    }

    #[test]
    fn rows_expand_channels_and_merge_keys_on_track_rows() {
        let s = seq();
        assert_eq!(rows(&s, &BTreeSet::new()).len(), 4);
        let r = rows(&s, &BTreeSet::from([0, 2]));
        // The transform expands to nine channels; camera cuts have none.
        assert_eq!(r.len(), 4 + 9);
        assert_eq!(r[1], Row::Channel(0, 0));
        // Two keys at 2 s (x and y) draw once on the track row.
        assert_eq!(row_times(&s, Row::Track(0)), vec![0.0, 2.0]);
        let at = items_at(&s, Row::Track(0), 1.98, 0.05);
        assert_eq!(at.len(), 2);
        assert!(items_at(&s, Row::Track(0), 1.0, 0.05).is_empty());
        assert_eq!(
            channel_labels(&s.tracks[1]),
            vec!["color R", "color G", "color B"]
        );
    }

    #[test]
    fn moving_items_snaps_to_frames_and_keeps_keys_sorted() {
        let s = seq();
        let items: Vec<(Item, f32)> = items_at(&s, Row::Track(0), 0.0, 0.01)
            .into_iter()
            .map(|i| (i, item_time(&s, i).unwrap()))
            .collect();
        // The key at 0 s dragged past the one at 2 s.
        let (m, now) = moved(&s, &items, 2.51, true);
        let c = &curves(&m.tracks[0])[0];
        assert_eq!(c.keys.len(), 2);
        assert!(c.keys[0].time < c.keys[1].time);
        assert_eq!(c.keys[1].time, 2.5, "snapped to a 30 fps frame");
        assert_eq!(item_time(&m, now[0]), Some(2.5));
        // Cuts and events move too, clamped into the sequence.
        let (m, _) = moved(
            &s,
            &[
                (Item::Cut { track: 2, index: 0 }, 1.0),
                (Item::Event { track: 3, index: 0 }, 3.0),
            ],
            10.0,
            true,
        );
        assert_eq!(item_time(&m, Item::Cut { track: 2, index: 0 }), Some(5.0));
        assert_eq!(item_time(&m, Item::Event { track: 3, index: 0 }), Some(5.0));
    }

    #[test]
    fn adding_and_deleting_keys() {
        let mut s = seq();
        // A key on the whole transform track holds the sampled values.
        let added = add_keys(&mut s, Row::Track(0), 1.0, &|_| 0.0);
        assert_eq!(added.len(), 9);
        assert_eq!(curve(&s, 0, 0).unwrap().sample(1.0), Some(2.0));
        // Empty channels get the fallback.
        add_keys(&mut s, Row::Channel(1, 2), 0.5, &|c| c as f32 * 0.125);
        assert_eq!(curve(&s, 1, 2).unwrap().keys[0].value, 0.25);
        let n = delete(&mut s, &added);
        assert_eq!(n, 9);
        assert_eq!(curve(&s, 0, 0).unwrap().keys.len(), 2);
        assert_eq!(delete(&mut s, &[Item::Cut { track: 2, index: 0 }]), 1);
        assert_eq!(delete(&mut s, &[Item::Cut { track: 2, index: 0 }]), 0);
    }

    #[test]
    fn tracks_move_and_go_with_their_expansion() {
        let mut s = seq();
        let mut expanded = BTreeSet::from([0, 3]);
        remove_track(&mut s, 1, &mut expanded);
        assert_eq!(s.tracks.len(), 3);
        assert_eq!(expanded, BTreeSet::from([0, 2]));
        assert_eq!(move_track(&mut s, 0, true), 0);
        assert_eq!(move_track(&mut s, 0, false), 1);
        assert_eq!(s.tracks[1].name, "Box");
    }

    #[test]
    fn playback_loops_in_the_range_or_stops_at_the_end() {
        let mut s = seq();
        assert_eq!(advance(&s, 4.9, 0.2, false), (5.0, false));
        s.loop_start = 1.0;
        s.loop_end = 2.0;
        let (t, playing) = advance(&s, 1.9, 0.2, true);
        assert!(playing && (t - 1.1).abs() < 1e-4, "{t}");
        // Outside the range, looping jumps into it.
        let (t, _) = advance(&s, 4.0, 0.0, true);
        assert!((1.0..2.0).contains(&t));
    }

    #[test]
    fn ruler_steps_and_mapping() {
        assert_eq!(ruler_step(100.0), 1.0);
        assert_eq!(ruler_step(1000.0), 0.1);
        assert_eq!(ruler_step(20.0), 5.0);
        let x = x_of(2.0, 100.0, 0.5, 50.0);
        assert!((time_at(x, 100.0, 0.5, 50.0) - 2.0).abs() < 1e-5);
        let (zoom, scroll) = fit(&seq(), 524.0);
        assert!((zoom - 100.0).abs() < 1e-3 && scroll < 0.0);
        assert_eq!(time_label(1.0, 30.0), "1.00 s · f30");
    }
}
