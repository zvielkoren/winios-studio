//! Canvas → device coordinate mapping for the mirror view.

/// Map a point on the desktop canvas to device points.
///
/// The device image (aspect ratio `device_w_pts : device_h_pts`) is assumed to be
/// drawn *contained* (letterboxed / pillarboxed) and centred in a canvas of
/// `canvas_w × canvas_h` pixels. Returns `None` when the point lies in the black
/// bars outside the image or when any dimension is not a positive finite number.
pub fn map_canvas_to_device(
    canvas_x: f64,
    canvas_y: f64,
    canvas_w: f64,
    canvas_h: f64,
    device_w_pts: f64,
    device_h_pts: f64,
) -> Option<(f64, f64)> {
    let valid = |v: f64| v.is_finite() && v > 0.0;
    if !(valid(canvas_w) && valid(canvas_h) && valid(device_w_pts) && valid(device_h_pts)) {
        return None;
    }
    if !(canvas_x.is_finite() && canvas_y.is_finite()) {
        return None;
    }
    let scale = (canvas_w / device_w_pts).min(canvas_h / device_h_pts);
    let image_w = device_w_pts * scale;
    let image_h = device_h_pts * scale;
    let off_x = (canvas_w - image_w) / 2.0;
    let off_y = (canvas_h - image_h) / 2.0;
    let x = canvas_x - off_x;
    let y = canvas_y - off_y;
    if x < 0.0 || y < 0.0 || x > image_w || y > image_h {
        return None;
    }
    let dx = (x / scale).clamp(0.0, device_w_pts);
    let dy = (y / scale).clamp(0.0, device_h_pts);
    Some((dx, dy))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: (f64, f64), b: (f64, f64)) -> bool {
        (a.0 - b.0).abs() < 1e-9 && (a.1 - b.1).abs() < 1e-9
    }

    #[test]
    fn exact_fit_scales_linearly() {
        let p = map_canvas_to_device(195.0, 422.0, 390.0, 844.0, 390.0, 844.0).unwrap();
        assert!(close(p, (195.0, 422.0)));
        let p = map_canvas_to_device(390.0, 844.0, 780.0, 1688.0, 390.0, 844.0).unwrap();
        assert!(close(p, (195.0, 422.0)));
    }

    #[test]
    fn pillarboxed_canvas() {
        // Wide canvas: 1000x844 showing a 390x844 device → bars of 305 px each side.
        assert_eq!(
            map_canvas_to_device(100.0, 400.0, 1000.0, 844.0, 390.0, 844.0),
            None
        );
        assert_eq!(
            map_canvas_to_device(900.0, 400.0, 1000.0, 844.0, 390.0, 844.0),
            None
        );
        let p = map_canvas_to_device(305.0, 0.0, 1000.0, 844.0, 390.0, 844.0).unwrap();
        assert!(close(p, (0.0, 0.0)));
        let p = map_canvas_to_device(695.0, 844.0, 1000.0, 844.0, 390.0, 844.0).unwrap();
        assert!(close(p, (390.0, 844.0)));
    }

    #[test]
    fn letterboxed_canvas() {
        // Landscape device 844x390 in a 844x844 canvas: bars of 227 px top/bottom, scale 1.
        assert_eq!(
            map_canvas_to_device(10.0, 100.0, 844.0, 844.0, 844.0, 390.0),
            None
        );
        let p = map_canvas_to_device(422.0, 422.0, 844.0, 844.0, 844.0, 390.0).unwrap();
        assert!(close(p, (422.0, 195.0)));
        // Downscaled: 422x422 canvas, scale 0.5.
        let p = map_canvas_to_device(211.0, 211.0, 422.0, 422.0, 844.0, 390.0).unwrap();
        assert!(close(p, (422.0, 195.0)));
    }

    #[test]
    fn rejects_invalid_input() {
        assert_eq!(map_canvas_to_device(1.0, 1.0, 0.0, 10.0, 10.0, 10.0), None);
        assert_eq!(map_canvas_to_device(1.0, 1.0, 10.0, 10.0, -1.0, 10.0), None);
        assert_eq!(
            map_canvas_to_device(f64::NAN, 1.0, 10.0, 10.0, 10.0, 10.0),
            None
        );
        assert_eq!(
            map_canvas_to_device(-0.5, 1.0, 10.0, 10.0, 10.0, 10.0),
            None
        );
        assert_eq!(
            map_canvas_to_device(1.0, 1.0, 10.0, f64::INFINITY, 10.0, 10.0),
            None
        );
    }
}
