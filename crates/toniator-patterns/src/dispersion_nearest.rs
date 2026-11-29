//! Exact bounded CPU lookup acceleration; source order, distance math and tie authority stay unchanged.
use super::*;

/// Caps optional dense lookup storage; sparse/large grids and allocation refusal use the original index.
const MAX_BYTES: usize = 16 * 1024 * 1024;

/// Reads immutable positions without copying completed guides or packing sites.
pub(super) trait NearestPoint {
    /// Returns canonical position bits without coordinate conversion or mutation.
    fn position(&self) -> Point2;
}
impl NearestPoint for Point2 {
    fn position(&self) -> Point2 {
        *self
    }
}
impl NearestPoint for RibbonPoint {
    fn position(&self) -> Point2 {
        self.point
    }
}

/// Retains stable site ordinals in row-major buckets and optional shared 5×5 stencils.
/// Query points in one coarse bucket reuse the same candidate list, including their 2×2 half-pitch mesh.
pub(super) struct PackedNearest<'a, T: NearestPoint> {
    sites: &'a [T],
    pitch: f64,
    x0: i64,
    y0: i64,
    nx: usize,
    ny: usize,
    offsets: Vec<usize>,
    ids: Vec<usize>,
    stencils: Option<(Vec<usize>, Vec<usize>)>,
}

impl<'a, T: NearestPoint> PackedNearest<'a, T> {
    /// Builds optional bounded acceleration without changing the original bucket/ordinal traversal.
    /// Empty, sparse, huge and allocation-refused layouts retain the exact HashMap fallback.
    /// # Errors
    /// Returns cancellation during bounded rows before any site position is changed.
    pub(super) fn new(
        sites: &'a [T],
        pitch: f64,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Option<Self>, PatternPipelineError> {
        if sites.is_empty() {
            return Ok(None);
        }
        let mut bounds = [i64::MAX, i64::MAX, i64::MIN, i64::MIN];
        for (i, p) in sites.iter().enumerate() {
            if i.is_multiple_of(1024) && cancel() {
                return Err(PatternPipelineError::new(
                    "evaluation.cancelled",
                    "ribbon lookup preparation was cancelled",
                ));
            }
            let p = p.position();
            let x = (p.x / pitch).floor() as i64;
            let y = (p.y / pitch).floor() as i64;
            bounds[0] = bounds[0].min(x);
            bounds[1] = bounds[1].min(y);
            bounds[2] = bounds[2].max(x);
            bounds[3] = bounds[3].max(y);
        }
        let Some(x0) = bounds[0].checked_sub(2) else {
            return Ok(None);
        };
        let Some(y0) = bounds[1].checked_sub(2) else {
            return Ok(None);
        };
        let Some(nx) = bounds[2]
            .checked_sub(x0)
            .and_then(|n| n.checked_add(3))
            .and_then(|n| usize::try_from(n).ok())
        else {
            return Ok(None);
        };
        let Some(ny) = bounds[3]
            .checked_sub(y0)
            .and_then(|n| n.checked_add(3))
            .and_then(|n| usize::try_from(n).ok())
        else {
            return Ok(None);
        };
        let Some(cells) = nx.checked_mul(ny) else {
            return Ok(None);
        };
        let Some(bytes) = cells
            .checked_mul(2)
            .and_then(|n| n.checked_add(1))
            .and_then(|n| n.checked_add(sites.len()))
            .and_then(|n| n.checked_mul(std::mem::size_of::<usize>()))
        else {
            return Ok(None);
        };
        if bytes > MAX_BYTES || cells > sites.len().saturating_mul(8).saturating_add(4096) {
            return Ok(None);
        }
        let mut offsets = Vec::new();
        let mut ids = Vec::new();
        let mut cursors = Vec::new();
        if offsets.try_reserve_exact(cells + 1).is_err()
            || ids.try_reserve_exact(sites.len()).is_err()
            || cursors.try_reserve_exact(cells).is_err()
        {
            return Ok(None);
        }
        offsets.resize(cells + 1, 0usize);
        ids.resize(sites.len(), 0);
        let bucket = |p: Point2| {
            ((p.y / pitch).floor() as i64 - y0) as usize * nx
                + ((p.x / pitch).floor() as i64 - x0) as usize
        };
        for (i, p) in sites.iter().enumerate() {
            if i.is_multiple_of(1024) && cancel() {
                return Err(PatternPipelineError::new(
                    "evaluation.cancelled",
                    "ribbon lookup preparation was cancelled",
                ));
            }
            offsets[bucket(p.position()) + 1] += 1;
        }
        for i in 1..offsets.len() {
            if i.is_multiple_of(1024) && cancel() {
                return Err(PatternPipelineError::new(
                    "evaluation.cancelled",
                    "ribbon lookup preparation was cancelled",
                ));
            }
            offsets[i] += offsets[i - 1];
        }
        cursors.extend_from_slice(&offsets[..cells]);
        for (i, p) in sites.iter().enumerate() {
            if i.is_multiple_of(1024) && cancel() {
                return Err(PatternPipelineError::new(
                    "evaluation.cancelled",
                    "ribbon lookup preparation was cancelled",
                ));
            }
            let cell = bucket(p.position());
            ids[cursors[cell]] = i;
            cursors[cell] += 1;
        }
        drop(cursors);
        let mut result = Self {
            sites,
            pitch,
            x0,
            y0,
            nx,
            ny,
            offsets,
            ids,
            stencils: None,
        };
        let cache_entries = sites.len().checked_mul(25);
        if let Some(entries) = cache_entries
            && let Some(cache_bytes) = entries
                .checked_add(cells + 1)
                .and_then(|n| n.checked_mul(std::mem::size_of::<usize>()))
                .and_then(|n| n.checked_add(bytes))
            && cache_bytes <= MAX_BYTES
        {
            let mut offsets = Vec::new();
            let mut ids = Vec::new();
            if offsets.try_reserve_exact(cells + 1).is_ok()
                && ids.try_reserve_exact(entries).is_ok()
            {
                for y in 0..ny {
                    if cancel() {
                        return Err(PatternPipelineError::new(
                            "evaluation.cancelled",
                            "ribbon stencil preparation was cancelled",
                        ));
                    }
                    for x in 0..nx {
                        offsets.push(ids.len());
                        for row in y.saturating_sub(2)..=(y + 2).min(ny - 1) {
                            for col in x.saturating_sub(2)..=(x + 2).min(nx - 1) {
                                let cell = row * nx + col;
                                ids.extend_from_slice(
                                    &result.ids[result.offsets[cell]..result.offsets[cell + 1]],
                                );
                            }
                        }
                    }
                }
                offsets.push(ids.len());
                result.stencils = Some((offsets, ids));
            }
        }
        Ok(Some(result))
    }

    /// Resolves the same local 5×5 winner with identical squared-distance operations and ordinal ties.
    /// Padded empty cells preserve queries up to two buckets outside occupied bounds.
    pub(super) fn nearest(&self, p: Point2) -> Option<usize> {
        let x = (p.x / self.pitch).floor() as i64;
        let y = (p.y / self.pitch).floor() as i64;
        let x = x
            .checked_sub(self.x0)
            .and_then(|x| usize::try_from(x).ok())?;
        let y = y
            .checked_sub(self.y0)
            .and_then(|y| usize::try_from(y).ok())?;
        if x >= self.nx || y >= self.ny {
            return None;
        }
        if let Some((offsets, ids)) = &self.stencils {
            let cell = y * self.nx + x;
            return self.closest(p, &ids[offsets[cell]..offsets[cell + 1]]);
        }
        let mut best = None;
        let mut squared = f64::INFINITY;
        for row in y.saturating_sub(2)..=(y + 2).min(self.ny - 1) {
            for col in x.saturating_sub(2)..=(x + 2).min(self.nx - 1) {
                let cell = row * self.nx + col;
                for &i in &self.ids[self.offsets[cell]..self.offsets[cell + 1]] {
                    let old = self.sites[i].position();
                    let d = (p.x - old.x).powi(2) + (p.y - old.y).powi(2);
                    if d < squared || (d == squared && best.is_none_or(|old| i < old)) {
                        squared = d;
                        best = Some(i);
                    }
                }
            }
        }
        best
    }

    /// Scans a shared stencil in original dy/dx/insertion order with unchanged f64 operations.
    fn closest(&self, p: Point2, ids: &[usize]) -> Option<usize> {
        let mut best = None;
        let mut squared = f64::INFINITY;
        for &i in ids {
            let old = self.sites[i].position();
            let d = (p.x - old.x).powi(2) + (p.y - old.y).powi(2);
            if d < squared || (d == squared && best.is_none_or(|old| i < old)) {
                squared = d;
                best = Some(i);
            }
        }
        best
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Checks cached and dense fallback lookups against the original traversal, including exact ties.
    /// # Panics
    /// Panics if any negative, boundary, out-of-range or equidistant query changes the chosen ordinal.
    #[test]
    fn stable_dense_and_stencil_queries_match_original_winners() {
        let mut source = RibbonIndex {
            pitch: 2.0,
            points: Vec::new(),
            cells: HashMap::new(),
        };
        for y in -8..=8 {
            for x in -8..=8 {
                source
                    .insert(Point2::new(x as f64 * 2.0, y as f64 * 2.0), 0, 0)
                    .unwrap();
            }
        }
        source.insert(Point2::new(0.0, 0.0), 0, 0).unwrap();
        let sites = source.points.iter().map(|p| p.point).collect::<Vec<_>>();
        let mut packed = PackedNearest::new(&sites, source.pitch, &|| false)
            .unwrap()
            .unwrap();
        assert!(packed.stencils.is_some());
        for cached in [true, false] {
            if !cached {
                packed.stencils = None;
            }
            for y in -90..=90 {
                for x in -90..=90 {
                    let p = Point2::new(x as f64 * 0.25, y as f64 * 0.25);
                    assert_eq!(
                        packed.nearest(p),
                        source.nearest(p),
                        "{p:?} cached={cached}"
                    );
                }
            }
        }
    }

    /// Declines sparse/huge optional tables and observes cancellation before lookup publication.
    /// # Panics
    /// Panics if acceleration allocates for a sparse span or ignores its preparation token.
    #[test]
    fn sparse_lookup_falls_back_and_preparation_is_cancellable() {
        let mut source = RibbonIndex {
            pitch: 1.0,
            points: Vec::new(),
            cells: HashMap::new(),
        };
        source.insert(Point2::new(0.0, 0.0), 0, 0).unwrap();
        source.insert(Point2::new(1000.0, 1000.0), 1, 0).unwrap();
        let sites = source.points.iter().map(|p| p.point).collect::<Vec<_>>();
        assert!(
            PackedNearest::new(&sites, source.pitch, &|| false)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            PackedNearest::new(&sites, source.pitch, &|| true)
                .err()
                .unwrap()
                .path(),
            "evaluation.cancelled"
        );
    }
}
