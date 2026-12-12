//! Compute the damage between frames.
use crate::core::{Point, Rectangle};

/// Diffs the damage regions given some previous and current primitives.
pub fn diff<T>(
    previous: &[T],
    current: &[T],
    bounds: impl Fn(&T) -> Vec<Rectangle>,
    diff: impl Fn(&T, &T) -> Vec<Rectangle>,
) -> Vec<Rectangle> {
    let damage = previous.iter().zip(current).flat_map(|(a, b)| diff(a, b));

    if previous.len() == current.len() {
        damage.collect()
    } else {
        let (smaller, bigger) = if previous.len() < current.len() {
            (previous, current)
        } else {
            (current, previous)
        };

        // Extend damage by the added/removed primitives
        damage
            .chain(bigger[smaller.len()..].iter().flat_map(bounds))
            .collect()
    }
}

/// Computes the damage regions given some previous and current primitives.
pub fn list<T>(
    previous: &[T],
    current: &[T],
    bounds: impl Fn(&T) -> Vec<Rectangle>,
    are_equal: impl Fn(&T, &T) -> bool,
) -> Vec<Rectangle> {
    diff(previous, current, &bounds, |a, b| {
        if are_equal(a, b) {
            vec![]
        } else {
            bounds(a).into_iter().chain(bounds(b)).collect()
        }
    })
}

/// How an element of the previous list lines up with the current one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pair {
    /// `previous[i]` and `current[j]` are the same.
    Same(usize, usize),
    /// `previous[i]` became `current[j]`.
    Changed(usize, usize),
    /// `previous[i]` is gone.
    Removed(usize),
    /// `current[j]` is new.
    Added(usize),
}

/// How far [`align`] looks ahead for the next element both lists share.
pub const ALIGN_WINDOW: usize = 64;

/// Lines up two lists that mostly share elements in the same order, the
/// way a scrolled list changes: elements leave at one end (or in the
/// middle) and others arrive, which shifts every index after them.
///
/// Greedy: on a mismatch it looks up to [`ALIGN_WINDOW`] elements ahead in
/// either list for the nearest element the other one has, and calls the
/// skipped ones removed or added; with no such element both are changed.
/// Pairs keep the order of both lists.
pub fn align<T>(
    previous: &[T],
    current: &[T],
    same: impl Fn(&T, &T) -> bool,
) -> Vec<Pair> {
    let mut pairs = Vec::with_capacity(previous.len().max(current.len()));
    let (mut i, mut j) = (0, 0);

    while i < previous.len() && j < current.len() {
        if same(&previous[i], &current[j]) {
            pairs.push(Pair::Same(i, j));
            i += 1;
            j += 1;
            continue;
        }

        let skip = (1..=ALIGN_WINDOW).find_map(|d| {
            if i + d < previous.len() && same(&previous[i + d], &current[j]) {
                Some((d, 0))
            } else if j + d < current.len()
                && same(&previous[i], &current[j + d])
            {
                Some((0, d))
            } else {
                None
            }
        });

        match skip {
            Some((removed, added)) => {
                pairs.extend((i..i + removed).map(Pair::Removed));
                pairs.extend((j..j + added).map(Pair::Added));
                i += removed;
                j += added;
            }
            None => {
                pairs.push(Pair::Changed(i, j));
                i += 1;
                j += 1;
            }
        }
    }

    pairs.extend((i..previous.len()).map(Pair::Removed));
    pairs.extend((j..current.len()).map(Pair::Added));
    pairs
}

/// Computes the damage regions of two lists lined up with [`align`]: none
/// for the same elements, `diff` for changed ones and `bounds` for removed
/// and added ones.
///
/// Unlike [`list`], an element leaving the start of a scrolled list does
/// not damage every element after it.
pub fn aligned<T>(
    previous: &[T],
    current: &[T],
    bounds: impl Fn(&T) -> Vec<Rectangle>,
    same: impl Fn(&T, &T) -> bool,
    diff: impl Fn(&T, &T) -> Vec<Rectangle>,
) -> Vec<Rectangle> {
    align(previous, current, same)
        .into_iter()
        .flat_map(|pair| match pair {
            Pair::Same(_, _) => Vec::new(),
            Pair::Changed(i, j) => diff(&previous[i], &current[j]),
            Pair::Removed(i) => bounds(&previous[i]),
            Pair::Added(j) => bounds(&current[j]),
        })
        .collect()
}

/// Groups the given damage regions that are close together inside the given
/// bounds.
pub fn group(mut damage: Vec<Rectangle>, bounds: Rectangle) -> Vec<Rectangle> {
    const AREA_THRESHOLD: f32 = 20_000.0;

    damage.sort_by(|a, b| {
        a.center()
            .distance(Point::ORIGIN)
            .total_cmp(&b.center().distance(Point::ORIGIN))
    });

    let mut output = Vec::new();
    let mut scaled = damage
        .into_iter()
        .filter_map(|region| region.intersection(&bounds))
        .filter(|region| region.width >= 1.0 && region.height >= 1.0);

    if let Some(mut current) = scaled.next() {
        for region in scaled {
            let union = current.union(&region);

            if union.area() - current.area() - region.area() <= AREA_THRESHOLD {
                current = union;
            } else {
                output.push(current);
                current = region;
            }
        }

        output.push(current);
    }

    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn align_finds_the_shift_of_a_scrolled_list() {
        // Two elements left the start, one arrived at the end.
        let previous = [1, 2, 3, 4, 5, 6];
        let current = [3, 4, 5, 6, 7];

        let pairs = align(&previous, &current, |a, b| a == b);

        assert_eq!(
            pairs,
            vec![
                Pair::Removed(0),
                Pair::Removed(1),
                Pair::Same(2, 0),
                Pair::Same(3, 1),
                Pair::Same(4, 2),
                Pair::Same(5, 3),
                Pair::Added(4),
            ]
        );
    }

    #[test]
    fn align_pairs_changed_elements_in_place() {
        let previous = [1, 2, 3];
        let current = [1, 9, 3, 4];

        let pairs = align(&previous, &current, |a, b| a == b);

        assert_eq!(
            pairs,
            vec![
                Pair::Same(0, 0),
                Pair::Changed(1, 1),
                Pair::Same(2, 2),
                Pair::Added(3),
            ]
        );
    }

    #[test]
    fn aligned_damage_is_only_what_moved_in_or_out() {
        let at = |y: f32| {
            Rectangle::new(
                Point::new(0.0, y),
                crate::core::Size::new(10.0, 10.0),
            )
        };
        let previous: Vec<f32> = (0..50).map(|i| i as f32 * 10.0).collect();
        let current: Vec<f32> = (3..55).map(|i| i as f32 * 10.0).collect();

        let damage = aligned(
            &previous,
            &current,
            |y| vec![at(*y)],
            |a, b| a == b,
            |a, b| vec![at(*a), at(*b)],
        );

        // 3 elements left, 5 arrived; `list` would damage all of them.
        assert_eq!(damage.len(), 8);
        assert!(
            list(&previous, &current, |y| vec![at(*y)], |a, b| a == b).len()
                > 50
        );
    }
}
