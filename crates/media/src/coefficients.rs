use streamlens_types::CoefficientPlane;

/// Keeps the non-zero coefficients of a coded plane. `crop` is the position of
/// the cropped picture in it.
pub(crate) fn compress<'a, T: Copy + Into<i32> + 'a>(
    rows: impl Iterator<Item = &'a [T]>,
    crop: (u32, u32),
) -> CoefficientPlane {
    let mut plane = CoefficientPlane {
        crop,
        row_starts: vec![0],
        columns: Vec::new(),
        values: Vec::new(),
    };
    for row in rows {
        for (x, &value) in row.iter().enumerate() {
            let value = value.into();
            if value != 0 {
                plane.columns.push(x as u16);
                plane.values.push(value);
            }
        }
        plane.row_starts.push(plane.columns.len() as u32);
    }
    plane.columns.shrink_to_fit();
    plane.values.shrink_to_fit();
    plane
}
