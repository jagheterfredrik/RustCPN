//! Own position from the device's location service (CoreLocation on iOS), or
//! a simulated track for trying the phone layout on a computer.

/// One position fix.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fix {
    pub lon: f64,
    pub lat: f64,
    /// Speed over ground in m/s, if known.
    pub speed: Option<f64>,
    /// Course over ground in degrees true, if known.
    pub course: Option<f64>,
    /// Horizontal accuracy (radius) in metres.
    pub accuracy: f64,
    /// When it was measured, seconds since 1970.
    pub time: f64,
}

/// Mean Earth radius in metres.
pub const EARTH_R: f64 = 6_371_008.8;

/// Great-circle distance in metres.
pub fn distance(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (lon1, lat1, lon2, lat2) = (a.0.to_radians(), a.1.to_radians(), b.0.to_radians(), b.1.to_radians());
    let h = ((lat2 - lat1) / 2.0).sin().powi(2) + lat1.cos() * lat2.cos() * ((lon2 - lon1) / 2.0).sin().powi(2);
    2.0 * EARTH_R * h.sqrt().asin()
}

/// Initial great-circle bearing from `a` to `b`, degrees true.
pub fn bearing(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (lon1, lat1, lon2, lat2) = (a.0.to_radians(), a.1.to_radians(), b.0.to_radians(), b.1.to_radians());
    let y = (lon2 - lon1).sin() * lat2.cos();
    let x = lat1.cos() * lat2.sin() - lat1.sin() * lat2.cos() * (lon2 - lon1).cos();
    y.atan2(x).to_degrees().rem_euclid(360.0)
}

/// "59°19.500N 18°05.433E" as two lines.
pub fn dm(lon: f64, lat: f64) -> (String, String) {
    let f = |v: f64, pos: char, neg: char, w: usize| {
        let a = v.abs();
        let d = a.floor();
        format!("{:0w$}°{:06.3}{}", d as i64, (a - d) * 60.0, if v >= 0.0 { pos } else { neg }, w = w)
    };
    (f(lat, 'N', 'S', 2), f(lon, 'E', 'W', 3))
}

/// The point `d` metres from (lon, lat) on bearing `deg` (short distances).
pub fn offset(lon: f64, lat: f64, deg: f64, d: f64) -> (f64, f64) {
    let b = deg.to_radians();
    let dlat = d * b.cos() / EARTH_R;
    let dlon = d * b.sin() / (EARTH_R * lat.to_radians().cos());
    (lon + dlon.to_degrees(), lat + dlat.to_degrees())
}

/// Seconds since 1970, now.
pub fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

pub enum Gps {
    #[cfg(target_os = "ios")]
    Device(ios::Location),
    /// A boat going straight at constant speed from where and when it started.
    Sim { start: (f64, f64), knots: f64, course: f64, t0: f64 },
}

impl Gps {
    /// The device's location service, where there is one. Asks for
    /// permission the first time.
    pub fn device() -> Option<Gps> {
        #[cfg(target_os = "ios")]
        return Some(Gps::Device(ios::Location::start()));
        #[cfg(not(target_os = "ios"))]
        None
    }

    /// `--sim-gps LON,LAT,KNOTS,COURSE`.
    pub fn sim(lon: f64, lat: f64, knots: f64, course: f64) -> Gps {
        Gps::Sim { start: (lon, lat), knots, course, t0: now() }
    }

    /// The latest fix, if any.
    pub fn latest(&self) -> Option<Fix> {
        match self {
            #[cfg(target_os = "ios")]
            Gps::Device(l) => l.latest(),
            Gps::Sim { start, knots, course, t0 } => {
                // A new fix each second, as a receiver would give.
                let t = now().floor();
                let speed = crate::units::kn_to_ms(*knots);
                let (lon, lat) = offset(start.0, start.1, *course, speed * (t - t0).max(0.0));
                // RUSTCPN_SIM_ACCURACY=M and RUSTCPN_SIM_AGE=S give a poor or
                // stale fix (for trying the GPS warnings).
                let dbg = crate::debug::debug();
                let accuracy = dbg.sim_accuracy.unwrap_or(5.0);
                let time = t - dbg.sim_age.unwrap_or(0.0);
                Some(Fix { lon, lat, speed: Some(speed), course: Some(*course), accuracy, time })
            }
        }
    }
}

/// The local time zone's offset from UTC in seconds (0 where unknown).
pub fn utc_offset() -> i64 {
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    // SAFETY: `+[NSTimeZone localTimeZone]` returns an NSTimeZone (checked
    // for nil) and `secondsFromGMT` an NSInteger, as declared here.
    unsafe {
        use objc2::runtime::AnyObject;
        use objc2::{class, msg_send};
        let tz: *mut AnyObject = msg_send![class!(NSTimeZone), localTimeZone];
        if !tz.is_null() {
            let s: isize = msg_send![tz, secondsFromGMT];
            return s as i64;
        }
    }
    0
}

/// "13:15", local time, for seconds since 1970.
pub fn clock(t: f64) -> String {
    let s = (t as i64 + utc_offset()).rem_euclid(86_400);
    format!("{:02}:{:02}", s / 3600, s % 3600 / 60)
}

/// A light tap from the phone (a long press took).
pub fn haptic() {
    #[cfg(target_os = "ios")]
    ios::haptic();
}

/// Keep the screen on (while navigating) or let it sleep again.
pub fn keep_awake(on: bool) {
    #[cfg(target_os = "ios")]
    ios::keep_awake(on);
    #[cfg(not(target_os = "ios"))]
    let _ = on;
}

#[cfg(target_os = "ios")]
mod ios {
    use super::Fix;
    use objc2::encode::{Encode, Encoding};
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send, msg_send_id};

    // Links CoreLocation so its classes exist at run time; declares nothing.
    #[link(name = "CoreLocation", kind = "framework")]
    unsafe extern "C" {}

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Coordinate {
        latitude: f64,
        longitude: f64,
    }

    // SAFETY: `Coordinate` is `repr(C)` with the two doubles of
    // CLLocationCoordinate2D in the same order, which is what the encoding says.
    unsafe impl Encode for Coordinate {
        const ENCODING: Encoding = Encoding::Struct("CLLocationCoordinate2D", &[f64::ENCODING, f64::ENCODING]);
    }

    /// A CLLocationManager updating continuously. Its `location` property
    /// holds the latest fix, so no delegate is needed: it is read when the
    /// app polls.
    pub struct Location {
        manager: Retained<AnyObject>,
    }

    impl Location {
        pub fn start() -> Location {
            // SAFETY: CLLocationManager's documented selectors, each sent
            // with its argument type (CLLocationAccuracy and CLLocationDistance
            // are doubles, CLActivityType an NSInteger, BOOL a bool); `new`
            // returns a retained object, never nil.
            unsafe {
                let manager: Retained<AnyObject> = msg_send_id![class!(CLLocationManager), new];
                // kCLLocationAccuracyBestForNavigation, kCLDistanceFilterNone,
                // CLActivityTypeOtherNavigation.
                let _: () = msg_send![&*manager, setDesiredAccuracy: -2.0f64];
                let _: () = msg_send![&*manager, setDistanceFilter: -1.0f64];
                let _: () = msg_send![&*manager, setActivityType: 4isize];
                // Left to itself iOS stops updating while the boat seems
                // still (drifting, slow in a harbour) and resumes late.
                let _: () = msg_send![&*manager, setPausesLocationUpdatesAutomatically: false];
                let _: () = msg_send![&*manager, requestWhenInUseAuthorization];
                let _: () = msg_send![&*manager, startUpdatingLocation];
                Location { manager }
            }
        }

        pub fn latest(&self) -> Option<Fix> {
            // SAFETY: `location` may be nil (an Option); a CLLocation's
            // `coordinate` is a CLLocationCoordinate2D (`Coordinate`), its
            // speed, course and accuracy doubles, and `timestamp` an NSDate.
            unsafe {
                let loc: Option<Retained<AnyObject>> = msg_send_id![&*self.manager, location];
                let loc = loc?;
                let c: Coordinate = msg_send![&*loc, coordinate];
                let speed: f64 = msg_send![&*loc, speed];
                let course: f64 = msg_send![&*loc, course];
                let accuracy: f64 = msg_send![&*loc, horizontalAccuracy];
                let date: Retained<AnyObject> = msg_send_id![&*loc, timestamp];
                let time: f64 = msg_send![&*date, timeIntervalSince1970];
                // Negative values mean "not known".
                (accuracy >= 0.0).then_some(Fix {
                    lon: c.longitude,
                    lat: c.latitude,
                    speed: (speed >= 0.0).then_some(speed),
                    course: (course >= 0.0).then_some(course),
                    accuracy,
                    time,
                })
            }
        }
    }

    pub fn haptic() {
        // SAFETY: alloc + `initWithStyle:` (an NSInteger;
        // UIImpactFeedbackStyleMedium) on UIImpactFeedbackGenerator, the
        // result checked for nil, then `impactOccurred` (no arguments).
        unsafe {
            let g: Option<Retained<AnyObject>> =
                msg_send_id![msg_send_id![class!(UIImpactFeedbackGenerator), alloc], initWithStyle: 1isize];
            if let Some(g) = g {
                let _: () = msg_send![&*g, impactOccurred];
            }
        }
    }

    pub fn keep_awake(on: bool) {
        // SAFETY: `+[UIApplication sharedApplication]` (checked for nil) and
        // its `idleTimerDisabled` BOOL property.
        unsafe {
            let app: *mut AnyObject = msg_send![class!(UIApplication), sharedApplication];
            if !app.is_null() {
                let _: () = msg_send![app, setIdleTimerDisabled: on];
            }
        }
    }
}
