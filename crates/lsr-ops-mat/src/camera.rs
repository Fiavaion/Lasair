//! Camera and light maths for `img.render`: right-handed world (Y up), a
//! camera looking down its −Z, WebGPU clip space (depth 0 to 1). Matrices
//! are column-major `[[f32; 4]; 4]` (column `c` is `m[c]`), as WGSL reads a
//! `mat4x4f` from a uniform buffer. Computed in `f64`, stored as `f32`.

pub type Mat4 = [[f32; 4]; 4];
type V3 = [f64; 3];

fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// `a` at unit length; `None` when it is (nearly) zero or not finite.
/// Scaled by its largest component first, so a long vector's squared
/// length cannot overflow.
fn normalize(a: V3) -> Option<V3> {
    let m = a.iter().fold(0.0f64, |m, v| m.max(v.abs()));
    if !(m.is_finite() && m > 0.0) {
        return None;
    }
    let b = a.map(|v| v / m);
    let l = dot(b, b).sqrt();
    (l * m > 1e-12).then(|| b.map(|v| v / l))
}

/// The unit direction at `azimuth` degrees around +Y (0 looks from +Z,
/// 90 from +X) and `elevation` degrees above the XZ plane.
pub fn direction(azimuth: f64, elevation: f64) -> V3 {
    let (az, el) = (azimuth.to_radians(), elevation.to_radians());
    [el.cos() * az.sin(), el.sin(), el.cos() * az.cos()]
}

/// A camera for one frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera {
    pub eye: V3,
    pub target: V3,
    /// Vertical field of view in degrees (perspective).
    pub fov: f64,
    /// World units from the bottom to the top of the image (orthographic).
    pub ortho_height: f64,
    pub near: f64,
    pub far: f64,
    pub perspective: bool,
    /// Width over height of the image.
    pub aspect: f64,
}

/// What the shaders need from a camera.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Matrices {
    pub view: Mat4,
    pub view_proj: Mat4,
    /// Projection scale of view-space X and Y (`proj[0][0]`, `proj[1][1]`).
    pub scale: [f32; 2],
    /// The camera's forward direction (for orthographic view vectors).
    pub forward: [f32; 3],
}

fn mul(a: &[[f64; 4]; 4], b: &[[f64; 4]; 4]) -> [[f64; 4]; 4] {
    let mut out = [[0.0; 4]; 4];
    for (c, col) in out.iter_mut().enumerate() {
        for (r, v) in col.iter_mut().enumerate() {
            *v = (0..4).map(|k| a[k][r] * b[c][k]).sum();
        }
    }
    out
}

fn to_f32(m: &[[f64; 4]; 4]) -> Mat4 {
    m.map(|c| c.map(|v| v as f32))
}

/// The farthest a camera or its target may be from the origin: further,
/// the view translation overflows an `f32`. Nothing renders sensibly there
/// anyway (an `f32` position has no precision left).
pub const MAX_COORD: f64 = 1e18;
/// The farthest near plane: further, `near · far / (near − far)` overflows
/// an `f32`.
pub const MAX_NEAR: f64 = 1e30;

impl Camera {
    /// Clamps the parameters to a usable camera: near above zero, far
    /// beyond near, field of view between 1° and 179°, a camera not on its
    /// target. Non-finite values fall back to the defaults. Positions are
    /// clamped to ±[`MAX_COORD`], the near plane to [`MAX_NEAR`] and the far
    /// one to the `f32` range, so
    /// every element of [`Self::matrices`] is a finite `f32`.
    pub fn sanitised(mut self) -> Self {
        let finite = |v: f64, d: f64| if v.is_finite() { v } else { d };
        self.eye = self
            .eye
            .map(|v| finite(v, 0.0).clamp(-MAX_COORD, MAX_COORD));
        self.target = self
            .target
            .map(|v| finite(v, 0.0).clamp(-MAX_COORD, MAX_COORD));
        self.fov = finite(self.fov, 45.0).clamp(1.0, 179.0);
        self.ortho_height = finite(self.ortho_height, 3.0).max(1e-6);
        self.near = finite(self.near, 0.05).clamp(1e-6, MAX_NEAR);
        self.far = finite(self.far, 100.0)
            .min(f64::from(f32::MAX))
            .max(self.near * 1.001);
        self.aspect = finite(self.aspect, 1.0).max(1e-6);
        if normalize(sub(self.target, self.eye)).is_none() {
            // A step the eye's magnitude cannot round away (`+= 1.0` is lost
            // past 2^53).
            self.eye[2] = self.target[2] + 1f64.max(self.target[2].abs() * 1e-6);
        }
        self
    }

    pub fn matrices(&self) -> Matrices {
        let c = self.sanitised();
        // `sanitised` leaves a direction; look down −Z rather than panic
        // if it ever does not.
        let f = normalize(sub(c.target, c.eye)).unwrap_or([0.0, 0.0, -1.0]);
        // Up is +Y unless the camera looks straight up or down.
        let up = if f[1].abs() > 0.999_999 {
            [0.0, 0.0, -f[1].signum()]
        } else {
            [0.0, 1.0, 0.0]
        };
        let s = normalize(cross(f, up)).expect("not parallel");
        let u = cross(s, f);
        let e = c.eye;
        let view = [
            [s[0], u[0], -f[0], 0.0],
            [s[1], u[1], -f[1], 0.0],
            [s[2], u[2], -f[2], 0.0],
            [-dot(s, e), -dot(u, e), dot(f, e), 1.0],
        ];
        let (n, fa) = (c.near, c.far);
        let proj = if c.perspective {
            let y = 1.0 / (c.fov.to_radians() * 0.5).tan();
            [
                [y / c.aspect, 0.0, 0.0, 0.0],
                [0.0, y, 0.0, 0.0],
                [0.0, 0.0, fa / (n - fa), -1.0],
                [0.0, 0.0, n * fa / (n - fa), 0.0],
            ]
        } else {
            let h = c.ortho_height;
            let w = h * c.aspect;
            [
                [2.0 / w, 0.0, 0.0, 0.0],
                [0.0, 2.0 / h, 0.0, 0.0],
                [0.0, 0.0, 1.0 / (n - fa), 0.0],
                [0.0, 0.0, n / (n - fa), 1.0],
            ]
        };
        Matrices {
            view: to_f32(&view),
            view_proj: to_f32(&mul(&proj, &view)),
            scale: [proj[0][0] as f32, proj[1][1] as f32],
            forward: [f[0] as f32, f[1] as f32, f[2] as f32],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(m: &Mat4, p: [f32; 3]) -> [f32; 4] {
        let mut out = [0.0; 4];
        for (r, o) in out.iter_mut().enumerate() {
            *o = m[0][r] * p[0] + m[1][r] * p[1] + m[2][r] * p[2] + m[3][r];
        }
        out
    }

    fn cam(perspective: bool) -> Camera {
        Camera {
            eye: [0.0, 0.0, 5.0],
            target: [0.0, 0.0, 0.0],
            fov: 90.0,
            ortho_height: 2.0,
            near: 1.0,
            far: 9.0,
            perspective,
            aspect: 2.0,
        }
    }

    #[test]
    fn perspective_maps_the_frustum_to_clip_space() {
        let m = cam(true).matrices();
        let ndc = |p| {
            let c = apply(&m.view_proj, p);
            [c[0] / c[3], c[1] / c[3], c[2] / c[3]]
        };
        let centre_near = ndc([0.0, 0.0, 4.0]);
        assert!(centre_near[2].abs() < 1e-6, "near plane at depth 0");
        let far = ndc([0.0, 0.0, -4.0]);
        assert!((far[2] - 1.0).abs() < 1e-5, "far plane at depth 1");
        // 90° vertical: at distance 5 the top of the view is y = 5.
        let top = ndc([0.0, 5.0, 0.0]);
        assert!((top[1] - 1.0).abs() < 1e-5, "{top:?}");
        let right = ndc([10.0, 0.0, 0.0]);
        assert!((right[0] - 1.0).abs() < 1e-5, "aspect 2: {right:?}");
    }

    #[test]
    fn orthographic_and_degenerate_cameras() {
        let m = cam(false).matrices();
        let c = apply(&m.view_proj, [2.0, 1.0, 0.0]);
        assert!((c[0] - 1.0).abs() < 1e-6 && (c[1] - 1.0).abs() < 1e-6 && c[3] == 1.0);
        // Looking straight down, at its own target, with NaN: still finite.
        for c in [
            Camera {
                eye: [0.0, 5.0, 0.0],
                ..cam(true)
            },
            Camera {
                eye: [0.0, 0.0, 0.0],
                ..cam(true)
            },
            Camera {
                fov: f64::NAN,
                near: -1.0,
                far: 0.0,
                ..cam(true)
            },
        ] {
            let m = c.matrices();
            assert!(m.view_proj.iter().flatten().all(|v| v.is_finite()), "{c:?}");
        }
        let d = direction(90.0, 0.0);
        assert!((d[0] - 1.0).abs() < 1e-12 && d[1].abs() < 1e-12);
    }

    fn all_finite(m: &Matrices) -> bool {
        m.view
            .iter()
            .chain(&m.view_proj)
            .flatten()
            .all(|v| v.is_finite())
            && m.scale.iter().chain(&m.forward).all(|v| v.is_finite())
    }

    /// An orbit camera at distance 0 sits on its target. Far from the
    /// origin (any target past 2^53, which an `f32` parameter reaches)
    /// the old one-unit step rounded away and `matrices` panicked.
    #[test]
    fn a_camera_on_its_target_far_from_the_origin_does_not_panic() {
        for at in [1e17, -1e17, 3.4e38, 1e300, f64::MAX] {
            let c = Camera {
                eye: [0.0, 0.0, at],
                target: [0.0, 0.0, at],
                ..cam(true)
            };
            let s = c.sanitised();
            assert!(normalize(sub(s.target, s.eye)).is_some(), "{at}: {s:?}");
            for perspective in [true, false] {
                let m = Camera { perspective, ..c }.matrices();
                assert!(all_finite(&m), "{at}: {m:?}");
            }
        }
    }

    /// Whatever the parameters (every one an `f32`, as a node's are, and
    /// past that range too), every matrix element is finite: positions are
    /// clamped to ±`MAX_COORD`, the near plane to `MAX_NEAR`, the far plane
    /// to the `f32` range.
    #[test]
    fn every_matrix_element_is_finite_for_any_parameters() {
        let values = [
            0.0,
            -0.0,
            1e-30,
            0.5,
            1.0,
            -1.0,
            179.0,
            1e6,
            -1e17,
            1e18,
            3.4e38,
            -3.4e38,
            1e300,
            -f64::MAX,
            f64::INFINITY,
            f64::NAN,
        ];
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut pick = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            values[(state % values.len() as u64) as usize]
        };
        for _ in 0..20_000 {
            let c = Camera {
                eye: [pick(), pick(), pick()],
                target: [pick(), pick(), pick()],
                fov: pick(),
                ortho_height: pick(),
                near: pick(),
                far: pick(),
                perspective: pick() > 0.0,
                aspect: pick(),
            };
            let m = c.matrices();
            assert!(all_finite(&m), "{c:?}: {m:?}");
        }
        // Eye and target as far apart as f64 allows: clamped, so the
        // direction is still the true one.
        let m = Camera {
            eye: [f64::MAX, 0.0, 0.0],
            target: [-f64::MAX, 0.0, 0.0],
            ..cam(true)
        }
        .matrices();
        assert_eq!(m.forward, [-1.0, 0.0, 0.0]);
    }
}
