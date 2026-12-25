//! Which links a node keeps.
//!
//! The nearest links alone lead only into the cluster of a node, and a graph of such nodes falls
//! apart. So a node prefers links in different directions, and it gives up a link whose other end
//! stays connected to it through a neighbor that they share. If there is none, the other end gets
//! a link to a neighbor of the node that has room for it.

/// Marks the candidates that are closer to the node than to each marked candidate before them.
/// `ranked` holds the distance of each candidate to the node, in ascending order.
fn spread_out<T, E>(
    ranked: &[(f64, T)],
    limit: usize,
    mut distance: impl FnMut(&T, &T) -> Result<f64, E>,
) -> Result<Vec<bool>, E> {
    let mut marked = vec![false; ranked.len()];
    let mut count = 0;
    for (index, (to_node, candidate)) in ranked.iter().enumerate() {
        if count == limit {
            break;
        }
        let mut closer_to_node = true;
        for (_, (_, other)) in ranked[..index]
            .iter()
            .enumerate()
            .filter(|(earlier, _)| marked[*earlier])
        {
            if distance(other, candidate)? <= *to_node {
                closer_to_node = false;
                break;
            }
        }
        if closer_to_node {
            marked[index] = true;
            count += 1;
        }
    }
    Ok(marked)
}

/// Chooses up to `limit` neighbors of a new node: first the ones in different directions, then
/// the nearest others.
pub(super) fn select<T, E>(
    mut ranked: Vec<(f64, T)>,
    limit: usize,
    distance: impl FnMut(&T, &T) -> Result<f64, E>,
) -> Result<Vec<T>, E> {
    if ranked.len() > limit {
        let marked = spread_out(&ranked, limit, distance)?;
        let mut others = limit - marked.iter().filter(|marked| **marked).count();
        let mut marks = marked.into_iter();
        ranked.retain(|_| {
            marks.next().unwrap_or(false) || {
                let keep = others > 0;
                others = others.saturating_sub(1);
                keep
            }
        });
    }
    Ok(ranked.into_iter().map(|(_, candidate)| candidate).collect())
}

/// The link to give up out of one too many, and whether both ends stay connected without it.
/// `shares_neighbor` tells whether the other end of a link also has a link to another neighbor of
/// the node.
pub(super) fn redundant<T, E>(
    ranked: &[(f64, T)],
    distance: impl FnMut(&T, &T) -> Result<f64, E>,
    mut shares_neighbor: impl FnMut(&T) -> Result<bool, E>,
) -> Result<(usize, bool), E> {
    let marked = spread_out(ranked, ranked.len(), distance)?;
    for spread in [false, true] {
        for index in (0..ranked.len()).rev() {
            if marked[index] == spread && shares_neighbor(&ranked[index].1)? {
                return Ok((index, true));
            }
        }
    }
    let farthest = marked.iter().rposition(|marked| !marked);
    Ok((farthest.unwrap_or(ranked.len() - 1), false))
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;

    use super::{redundant, select};

    /// Candidates on a line, ranked by their distance to a node at zero.
    fn on_a_line(positions: &[f64]) -> Vec<(f64, f64)> {
        let mut ranked = positions
            .iter()
            .map(|position| (position.abs(), *position))
            .collect::<Vec<_>>();
        ranked.sort_by(|left, right| left.0.total_cmp(&right.0));
        ranked
    }

    fn between() -> impl Fn(&f64, &f64) -> Result<f64, Infallible> {
        |left, right| Ok((left - right).abs())
    }

    fn at(position: f64) -> impl Fn(&f64) -> bool {
        move |other| (other - position).abs() < f64::EPSILON
    }

    #[test]
    fn should_link_a_new_node_in_each_direction_before_its_nearest_neighbors() {
        // Arrange
        let ranked = on_a_line(&[1.0, 2.0, 3.0, 4.0, -9.0]);

        // Act
        let selected = select(ranked, 3, between()).expect("infallible");

        // Assert
        assert_eq!(selected.len(), 3);
        for expected in [1.0, 2.0, -9.0] {
            assert!(selected.iter().any(at(expected)), "{selected:?}");
        }
    }

    #[test]
    fn should_give_up_the_farthest_link_that_another_link_covers() {
        // Arrange
        let ranked = on_a_line(&[1.0, 2.0, 3.0, -9.0]);

        // Act
        let (index, connected) = redundant(&ranked, between(), |_| Ok(true)).expect("infallible");

        // Assert
        assert!(at(3.0)(&ranked[index].1), "{index}");
        assert!(connected);
    }

    #[test]
    fn should_give_up_a_link_whose_end_stays_connected() {
        // Arrange
        let ranked = on_a_line(&[1.0, 2.0, 3.0, -9.0]);

        // Act
        let covered = redundant(&ranked, between(), |other| Ok(at(2.0)(other)));
        let direction = redundant(&ranked, between(), |other| Ok(at(-9.0)(other)));

        // Assert
        let (index, connected) = covered.expect("infallible");
        assert!(at(2.0)(&ranked[index].1) && connected, "{index}");
        let (index, connected) = direction.expect("infallible");
        assert!(at(-9.0)(&ranked[index].1) && connected, "{index}");
    }

    #[test]
    fn should_report_a_link_whose_end_loses_its_connection() {
        // Arrange
        let ranked = on_a_line(&[1.0, 2.0, 3.0, -9.0]);

        // Act
        let (index, connected) = redundant(&ranked, between(), |_| Ok(false)).expect("infallible");

        // Assert
        assert!(at(3.0)(&ranked[index].1), "{index}");
        assert!(!connected);
    }
}
