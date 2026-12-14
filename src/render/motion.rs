//! Render-side smoothing of mechos motion. Nothing here feeds back into
//! the physics or the network: the fixed-step simulation, the MP
//! snapshots and reconcile stay exactly as they are, and only the poses
//! handed to the renderer (and the camera target) change.
//!
//! - [`PoseTrack`] draws a car between its last two physics poses, one
//!   quantum behind the simulation, so a car stepped in whole
//!   `max_quant` quanta (multiplayer) moves every rendered frame instead
//!   of holding still for a few frames and jumping.
//! - [`CameraDamper`] eases the chase camera's position and orientation
//!   toward the pose the chase computed, with a critically damped spring
//!   (no overshoot), tunable in Tweaks.
//! - [`WheelAnim`] spins each wheel from the ground speed, turns the
//!   steering wheels with the rudder and lifts or drops each wheel by its
//!   own contact with the ground.

use crate::space::Transform;
use glam::{Quat, Vec3};

/// A pose jump larger than this (world units) is a teleport, respawn or
/// snap, not motion: draw the new pose at once.
pub const SNAP_DISTANCE: f32 = 40.0;

fn lerp_pose(a: &Transform, b: &Transform, t: f32, period: (f32, f32)) -> Transform {
    let short = |from: f32, to: f32, span: f32| {
        let mut d = to - from;
        if span > 0.0 {
            d = (d + span * 0.5).rem_euclid(span) - span * 0.5;
        }
        d
    };
    let mut disp = a.disp
        + Vec3::new(
            short(a.disp.x, b.disp.x, period.0),
            short(a.disp.y, b.disp.y, period.1),
            b.disp.z - a.disp.z,
        ) * t;
    if period.0 > 0.0 {
        disp.x = disp.x.rem_euclid(period.0);
    }
    if period.1 > 0.0 {
        disp.y = disp.y.rem_euclid(period.1);
    }
    Transform {
        disp,
        rot: a.rot.slerp(b.rot, t),
        scale: a.scale + (b.scale - a.scale) * t,
    }
}

fn pose_distance(a: &Transform, b: &Transform, period: (f32, f32)) -> f32 {
    let p = lerp_pose(a, b, 1.0, period);
    let mut d = p.disp - a.disp;
    if period.0 > 0.0 {
        d.x = (d.x + period.0 * 0.5).rem_euclid(period.0) - period.0 * 0.5;
    }
    if period.1 > 0.0 {
        d.y = (d.y + period.1 * 0.5).rem_euclid(period.1) - period.1 * 0.5;
    }
    d.length()
}

/// The last two physics poses of one car and the rendered pose between
/// them.
#[derive(Clone, Debug, Default)]
pub struct PoseTrack {
    prev: Option<Transform>,
    curr: Option<Transform>,
    /// Pose drawn this frame.
    pub drawn: Option<Transform>,
}

impl PoseTrack {
    /// Record the pose after this frame's physics. `stepped` is true when
    /// at least one whole quantum ran; otherwise the current pose is kept
    /// and only the blend moves on.
    pub fn record(&mut self, pose: Transform, stepped: bool, period: (f32, f32)) {
        match (self.prev, self.curr) {
            (Some(_), Some(curr)) if stepped => {
                let jump = pose_distance(&curr, &pose, period) > SNAP_DISTANCE;
                self.prev = Some(if jump { pose } else { curr });
                self.curr = Some(pose);
                if jump {
                    self.drawn = Some(pose);
                }
            }
            (Some(_), Some(curr)) if !stepped && pose_distance(&curr, &pose, period) < 1e-6 => {}
            (Some(_), Some(curr)) => {
                // No quantum: a reconcile offset or decay may still move
                // the drawn pose. Carry the change into both ends so the
                // blend keeps its place.
                let d = pose.disp - curr.disp;
                let rot = pose.rot * curr.rot.inverse();
                let shift = |t: &Transform| Transform {
                    disp: t.disp + d,
                    rot: rot * t.rot,
                    scale: pose.scale,
                };
                self.prev = self.prev.as_ref().map(shift);
                self.curr = Some(pose);
            }
            _ => {
                self.prev = Some(pose);
                self.curr = Some(pose);
                self.drawn = Some(pose);
            }
        }
    }

    /// Follow `pose` directly: no blending until the next quantum. For a
    /// held car (train ride, pad lock) that something other than physics
    /// moves every frame.
    pub fn hold_at(&mut self, pose: Transform) {
        self.prev = Some(pose);
        self.curr = Some(pose);
        self.drawn = Some(pose);
    }

    /// Blend from the previous pose to the current one by `alpha`, the
    /// fraction of the next quantum already elapsed (`carry / quant`).
    pub fn blend(&mut self, alpha: f32, period: (f32, f32)) -> Transform {
        let (Some(prev), Some(curr)) = (self.prev, self.curr) else {
            return self.drawn.unwrap_or(Transform::IDENTITY);
        };
        let drawn = lerp_pose(&prev, &curr, alpha.clamp(0.0, 1.0), period);
        self.drawn = Some(drawn);
        drawn
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Move every stored pose by `shift` (a torus rebase), keeping the
    /// blend where it is.
    pub fn shift(&mut self, shift: Vec3) {
        for pose in [&mut self.prev, &mut self.curr, &mut self.drawn]
            .into_iter()
            .flatten()
        {
            pose.disp += shift;
        }
    }
}

/// A camera turn larger than this between frames (radians) is a reset
/// (respawn, escave exit, teleport), not motion.
pub const SNAP_ANGLE: f32 = 1.0;

/// Critically damped spring state for the chase camera.
#[derive(Clone, Debug, Default)]
pub struct CameraDamper {
    loc: Option<Vec3>,
    rot: Option<Quat>,
    vel: Vec3,
    ang_vel: Vec3,
}

/// Advance a critically damped spring toward `target` by `dt`.
/// Exact solution for a constant target over the step.
fn spring(x: f32, v: f32, target: f32, omega: f32, dt: f32) -> (f32, f32) {
    let d = x - target;
    let e = (-omega * dt).exp();
    let t = (v + omega * d) * dt;
    (target + (d + t) * e, (v - omega * t) * e)
}

fn spring3(x: Vec3, v: Vec3, target: Vec3, omega: f32, dt: f32) -> (Vec3, Vec3) {
    let (a, va) = spring(x.x, v.x, target.x, omega, dt);
    let (b, vb) = spring(x.y, v.y, target.y, omega, dt);
    let (c, vc) = spring(x.z, v.z, target.z, omega, dt);
    (Vec3::new(a, b, c), Vec3::new(va, vb, vc))
}

/// Rotation vector (axis * angle, shortest arc) of `q`.
fn rotvec(q: Quat) -> Vec3 {
    let q = if q.w < 0.0 { -q } else { q };
    let v = Vec3::new(q.x, q.y, q.z);
    let len = v.length();
    if len < 1e-6 {
        v * 2.0
    } else {
        v * (2.0 * len.atan2(q.w) / len)
    }
}

impl CameraDamper {
    /// Move the stored camera position by `shift` (a torus rebase).
    pub fn shift(&mut self, shift: Vec3) {
        if let Some(l) = self.loc.as_mut() {
            *l += shift;
        }
    }

    /// Ease (`loc`, `rot`) toward the chase pose. `omega` is the spring
    /// frequency in rad/s: higher follows tighter. `omega <= 0` disables
    /// the damper and returns the chase pose unchanged. A jump over
    /// [`SNAP_DISTANCE`], or a turn over [`SNAP_ANGLE`] (teleport, respawn,
    /// escave exit, camera reset), snaps.
    pub fn apply(&mut self, loc: Vec3, rot: Quat, dt: f32, omega: f32) -> (Vec3, Quat) {
        let turned = self
            .rot
            .is_some_and(|r| rotvec(rot * r.inverse()).length() > SNAP_ANGLE);
        let reset = omega <= 0.0
            || dt <= 0.0
            || self.loc.is_none()
            || turned
            || self.loc.is_some_and(|l| (l - loc).length() > SNAP_DISTANCE);
        if reset {
            self.loc = Some(loc);
            self.rot = Some(rot);
            self.vel = Vec3::ZERO;
            self.ang_vel = Vec3::ZERO;
            return (loc, rot);
        }
        let (l, v) = spring3(self.loc.unwrap(), self.vel, loc, omega, dt);
        self.loc = Some(l);
        self.vel = v;

        let cur = self.rot.unwrap();
        // Error of the target relative to the current orientation.
        let err = rotvec(rot * cur.inverse());
        let (step, av) = spring3(Vec3::ZERO, self.ang_vel, err, omega, dt);
        let next = (Quat::from_scaled_axis(step) * cur).normalize();
        // Carry the angular velocity into the new frame (same world axes).
        self.ang_vel = av;
        self.rot = Some(next);
        (l, next)
    }
}

/// Per-wheel animation of one car.
#[derive(Clone, Debug, Default)]
pub struct WheelAnim {
    /// Spin angle of each wheel, radians.
    pub spin: Vec<f32>,
    /// Compression of each wheel, world units: positive lifts the wheel
    /// into the body (pressed), negative lets it hang (airborne).
    pub compress: Vec<f32>,
    /// Steering angle of the front wheels, radians.
    pub steer: f32,
    last: Option<Vec3>,
}

/// How far a wheel may hang below its rest position, world units.
pub const MAX_DROOP: f32 = 3.0;
/// How far a wheel may be pressed up into the body, world units.
pub const MAX_COMPRESS: f32 = 2.5;

impl WheelAnim {
    /// Move the stored last position by `shift` (a torus rebase).
    pub fn shift(&mut self, shift: Vec3) {
        if let Some(l) = self.last.as_mut() {
            *l += shift;
        }
    }

    /// Advance the animation by `dt` seconds.
    ///
    /// `drawn` is the pose drawn this frame; the ground speed comes from
    /// how far it moved since the last frame, along the car's nose (so it
    /// is in world units per second whatever the physics time scale).
    /// `rudder` is the steering angle, `wheels` the wheel mounts in car
    /// space with their radii, and `ground` the ground height under each
    /// wheel (same order). `period` is the torus size.
    pub fn update(
        &mut self,
        dt: f32,
        drawn: &Transform,
        period: (f32, f32),
        rudder: f32,
        wheels: &[([f32; 3], f32)],
        ground: &[Option<f32>],
    ) {
        self.spin.resize(wheels.len(), 0.0);
        self.compress.resize(wheels.len(), 0.0);
        // Steering follows the rudder; eased so a key tap does not snap.
        let k = 1.0 - (-dt * 12.0).exp();
        self.steer += (rudder - self.steer) * k;
        let forward_speed = match self.last {
            Some(prev) if dt > 0.0 => {
                let d = lerp_pose(
                    &Transform {
                        disp: prev,
                        ..Transform::IDENTITY
                    },
                    &Transform {
                        disp: drawn.disp,
                        ..Transform::IDENTITY
                    },
                    1.0,
                    period,
                )
                .disp
                    - prev;
                let v = d.dot(drawn.rot * Vec3::Y) / dt;
                if v.abs() > 400.0 { 0.0 } else { v }
            }
            _ => 0.0,
        };
        self.last = Some(drawn.disp);
        for (i, &(pos, radius)) in wheels.iter().enumerate() {
            let r = radius.max(1.0);
            self.spin[i] =
                (self.spin[i] + forward_speed * dt / r).rem_euclid(std::f32::consts::TAU);
            let mount = drawn.transform_point(Vec3::from(pos));
            // Wheel centre sits `radius` above the contact; compare the
            // bottom of the wheel with the ground under it.
            let target = match ground.get(i).copied().flatten() {
                Some(g) => (g + r - mount.z).clamp(-MAX_DROOP, MAX_COMPRESS),
                None => -MAX_DROOP,
            };
            let c = &mut self.compress[i];
            *c += (target - *c) * (1.0 - (-dt * 15.0).exp());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: f32) -> Transform {
        Transform {
            disp: Vec3::new(x, 0.0, 0.0),
            rot: Quat::IDENTITY,
            scale: 1.0,
        }
    }

    #[test]
    fn stepped_poses_blend_one_quantum_behind() {
        let mut t = PoseTrack::default();
        let p = (0.0, 0.0);
        t.record(at(0.0), true, p);
        t.record(at(10.0), true, p);
        // Half way into the next quantum: half way from 0 to 10.
        assert!((t.blend(0.5, p).disp.x - 5.0).abs() < 1e-4);
        // Frames without a quantum keep moving along the same segment.
        t.record(at(10.0), false, p);
        assert!((t.blend(0.9, p).disp.x - 9.0).abs() < 1e-4);
        t.record(at(20.0), true, p);
        assert!((t.blend(0.0, p).disp.x - 10.0).abs() < 1e-4);
    }

    #[test]
    fn blend_is_even_across_frames_of_uneven_length() {
        // Quanta every 0.1 s of physics time, frames of 1/60 s: the drawn
        // x must advance by the same amount each frame once warmed up.
        let mut t = PoseTrack::default();
        let p = (0.0, 0.0);
        let (mut carry, mut x) = (0.0f32, 0.0f32);
        let mut xs = Vec::new();
        for _ in 0..60 {
            carry += 1.0 / 60.0;
            let mut stepped = false;
            while carry >= 0.1 {
                carry -= 0.1;
                x += 1.0;
                stepped = true;
            }
            t.record(at(x), stepped, p);
            xs.push(t.blend(carry / 0.1, p).disp.x);
        }
        let d: Vec<f32> = xs.windows(2).map(|w| w[1] - w[0]).collect();
        let tail = &d[12..];
        let mean = tail.iter().sum::<f32>() / tail.len() as f32;
        let var = tail.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / tail.len() as f32;
        assert!(var < 1e-6, "variance {var}, deltas {tail:?}");
    }

    #[test]
    fn hold_at_draws_the_pose_with_no_lag() {
        let mut t = PoseTrack::default();
        let p = (4096.0, 16384.0);
        t.record(at(10.0), true, p);
        t.record(at(20.0), true, p);
        t.hold_at(at(25.0));
        for alpha in [0.0, 0.5, 1.0] {
            assert!((t.blend(alpha, p).disp.x - 25.0).abs() < 1e-4);
        }
    }

    #[test]
    fn teleport_snaps() {
        let mut t = PoseTrack::default();
        let p = (0.0, 0.0);
        t.record(at(0.0), true, p);
        t.record(at(5.0), true, p);
        t.record(at(500.0), true, p);
        assert!((t.blend(0.3, p).disp.x - 500.0).abs() < 1e-4);
    }

    #[test]
    fn torus_shift_keeps_the_blend() {
        let mut t = PoseTrack::default();
        let p = (4096.0, 16384.0);
        t.record(at(10.0), true, p);
        t.record(at(20.0), true, p);
        let before = t.blend(0.5, p).disp.x;
        let shift = Vec3::new(-4096.0, 0.0, 0.0);
        t.shift(shift);
        // A blended pose is wrapped into the level, so a whole-tile shift
        // leaves it where it was, and the shifted physics pose that follows
        // is no jump: the blend does not snap to it.
        let after = t.blend(0.5, p).disp.x;
        assert!((after - before).abs() < 1e-3, "{before} {after}");
        t.record(at(20.0 - 4096.0), false, p);
        assert!((t.blend(0.5, p).disp.x - before).abs() < 1e-3);
        let mut d = CameraDamper::default();
        d.apply(Vec3::new(5.0, 0.0, 0.0), Quat::IDENTITY, 1.0 / 60.0, 10.0);
        d.shift(shift);
        // Following a target moved by the same shift does not snap or lag.
        let (l, _) = d.apply(
            Vec3::new(5.0, 0.0, 0.0) + shift,
            Quat::IDENTITY,
            1.0 / 60.0,
            10.0,
        );
        assert!((l.x - (5.0 - 4096.0)).abs() < 1e-3, "{l:?}");
        let mut w = WheelAnim::default();
        let wheels = [([0.0; 3], 4.0)];
        let along = |y: f32| Transform {
            disp: Vec3::new(0.0, y, 0.0),
            ..at(0.0)
        };
        w.update(1.0 / 60.0, &along(16383.0), p, 0.0, &wheels, &[None]);
        // The car crosses the seam and the rebase shifts the stored position.
        w.shift(Vec3::new(0.0, -16384.0, 0.0));
        w.update(1.0 / 60.0, &along(1.0), p, 0.0, &wheels, &[None]);
        assert!(w.spin[0] > 0.0, "spin lost across the shift: {}", w.spin[0]);
    }

    #[test]
    fn damper_snaps_on_orientation_reset() {
        let mut d = CameraDamper::default();
        d.apply(Vec3::ZERO, Quat::IDENTITY, 1.0 / 60.0, 10.0);
        let turned = Quat::from_rotation_z(2.0);
        let (_, r) = d.apply(Vec3::ZERO, turned, 1.0 / 60.0, 10.0);
        assert!(r.dot(turned).abs() > 0.9999, "did not snap: {r:?}");
        // A small turn is still eased.
        let mut d = CameraDamper::default();
        d.apply(Vec3::ZERO, Quat::IDENTITY, 1.0 / 60.0, 10.0);
        let small = Quat::from_rotation_z(0.1);
        let (_, r) = d.apply(Vec3::ZERO, small, 1.0 / 60.0, 10.0);
        assert!(
            r.dot(small).abs() < 0.9999,
            "snapped on a small turn: {r:?}"
        );
    }

    #[test]
    fn damper_converges_without_overshoot() {
        let mut d = CameraDamper::default();
        d.apply(Vec3::ZERO, Quat::IDENTITY, 1.0 / 60.0, 10.0);
        let target = Vec3::new(10.0, 0.0, 0.0);
        let mut last = 0.0;
        for _ in 0..120 {
            let (l, _) = d.apply(target, Quat::IDENTITY, 1.0 / 60.0, 10.0);
            assert!(l.x >= last - 1e-5 && l.x <= 10.0 + 1e-4);
            last = l.x;
        }
        assert!((last - 10.0).abs() < 0.05);
        let (l, _) = d.apply(target, Quat::IDENTITY, 1.0 / 60.0, 0.0);
        assert_eq!(l, target);
    }
}
