//! Images, and every halving of them a device reads them by from afar.

use alloc::vec::Vec;

use tairix_util::fallible;

use crate::Refused;

/// An image, its halvings after it: each level's texels, a row after another, and its layers
/// one after another.
pub(crate) type Halved<T> = Vec<Vec<T>>;

/// `texels`, layers `wide` by `tall` of them one after another, and every halving of each by
/// `mean`.
///
/// # Errors
///
/// [`Refused::Memory`] where there is no room for them.
pub(crate) fn halvings<T: Copy>(
    texels: Vec<T>,
    (mut wide, mut tall): (usize, usize),
    mean: impl Fn([T; 4]) -> T,
) -> Result<Halved<T>, Refused> {
    let layers = texels.len() / (wide * tall).max(1);
    let mut levels = Vec::new();
    if !fallible::reserve(&mut levels, wide.max(tall).max(1).ilog2() as usize + 1) {
        return Err(Refused::Memory);
    }
    levels.push(texels);
    while wide.max(tall) > 1 {
        let last = levels.last().map_or(&[][..], Vec::as_slice);
        let (across, down) = ((wide / 2).max(1), (tall / 2).max(1));
        let next = last.chunks_exact(wide * tall).flat_map(|layer| {
            let mean = &mean;
            (0..across * down).map(move |at| {
                let (row, column) = (2 * (at / across), 2 * (at % across));
                mean([(0, 0), (0, 1), (1, 0), (1, 1)].map(|(by, over)| {
                    layer[(row + by).min(tall - 1) * wide + (column + over).min(wide - 1)]
                }))
            })
        });
        let next = fallible::collected(across * down * layers, next).ok_or(Refused::Memory)?;
        levels.push(next);
        (wide, tall) = (across, down);
    }
    Ok(levels)
}

/// The mean of four texels of bytes.
pub(crate) fn mean_bytes<const N: usize>(four: [[u8; N]; 4]) -> [u8; N] {
    core::array::from_fn(|part| {
        let sum: u16 = four.iter().map(|texel| u16::from(texel[part])).sum();
        u8::try_from((sum + 2) / 4).unwrap_or(u8::MAX)
    })
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;

    /// Each layer is halved by itself until there is one texel of it, a side of one staying so.
    #[test]
    fn every_layer_is_halved_to_one_texel() {
        let first: Vec<[u8; 1]> = (0..8).map(|at| [at * 10]).collect();
        let mut texels = first.clone();
        texels.extend([[200]; 8]);
        let levels = halvings(texels.clone(), (4, 2), mean_bytes).expect("halved");
        assert_eq!(levels[0], texels);
        assert_eq!(levels[1], [[25], [45], [200], [200]]);
        assert_eq!(levels[2], [[35], [200]]);
        assert_eq!(levels.len(), 3);
        assert_eq!(
            halvings(vec![[7u8]], (1, 1), mean_bytes),
            Ok(vec![vec![[7]]])
        );
    }

    #[test]
    fn a_mean_is_to_the_nearest() {
        assert_eq!(
            mean_bytes([[255, 0], [255, 1], [255, 0], [255, 0]]),
            [255, 0]
        );
        assert_eq!(mean_bytes([[1, 0], [0, 3], [1, 0], [0, 3]]), [1, 2]);
    }
}
