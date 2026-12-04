use super::*;

#[test]
fn aliases() {
    let epsg = "http://www.opengis.net/def/crs/EPSG/0/4326";
    for a in [
        epsg,
        "https://www.opengis.net/def/crs/EPSG/0/4326",
        "urn:ogc:def:crs:EPSG::4326",
        "urn:ogc:def:crs:EPSG:6.6:4326",
        "URN:OGC:DEF:CRS:epsg::4326",
        "EPSG:4326",
        "http://www.opengis.net/def/crs/EPSG/9.9.1/4326",
    ] {
        assert_eq!(lookup(a), Some(EPSG_4326), "{a}");
    }
    for a in [
        CRS84_IRI,
        "https://www.opengis.net/def/crs/OGC/1.3/CRS84",
        "urn:ogc:def:crs:OGC:1.3:CRS84",
        "urn:ogc:def:crs:OGC::CRS84",
        "http://www.opengis.net/def/crs/OGC/0/CRS84",
        "CRS:84",
    ] {
        assert_eq!(lookup(a), Some(CRS84), "{a}");
    }
    assert_eq!(lookup("urn:ogc:def:crs:OGC::CRS84h"), Some(CRS84H));
    assert_eq!(lookup("EPSG:4979"), Some(EPSG_4979));
    assert_eq!(
        lookup("http://www.opengis.net/def/crs/EPSG/4326"),
        Some(EPSG_4326_LEGACY)
    );
    assert!(!EPSG_4326_LEGACY.lat_first());
    for a in [
        "http://www.opengis.net/def/crs/EPSG/0/3857",
        "http://www.opengis.net/def/crs/EPSG/0/900913",
        "EPSG:900913",
        "urn:ogc:def:crs:EPSG::3857",
    ] {
        assert_eq!(lookup(a), Some(WEB_MERCATOR), "{a}");
    }
    assert_eq!(lookup("http://example.org/crs/mars"), None);
    #[cfg(not(feature = "epsg"))]
    assert_eq!(lookup("http://www.opengis.net/def/crs/EPSG/0/27700"), None);
    assert_eq!(lookup("EPSG"), None);
}

/// A CRS registered from a proj4 string transforms like the built-in one it
/// duplicates (UTM zone 31 north), and a national grid round-trips.
#[cfg(feature = "proj4")]
#[test]
fn registered_crss_transform() {
    let utm = register(
        "http://example.org/crs/test-utm31",
        "+proj=utm +zone=31 +datum=WGS84 +units=m +no_defs",
        false,
    )
    .unwrap();
    assert_eq!(lookup("http://example.org/crs/test-utm31"), Some(utm));
    assert_eq!(utm.kind(), CrsKind::Projected);
    let builtin = CrsId::utm(31, false).unwrap();
    for (lon, lat) in [(3.0, 0.0), (2.35, 48.85), (0.5, 60.0), (5.9, -10.0)] {
        let a = from_lonlat(utm, lon, lat).unwrap();
        let b = from_lonlat(builtin, lon, lat).unwrap();
        assert!(
            (a.0 - b.0).abs() < 1e-3 && (a.1 - b.1).abs() < 1e-3,
            "{a:?} {b:?}"
        );
        let (lo, la) = to_lonlat(utm, a.0, a.1).unwrap();
        assert!((lo - lon).abs() < 1e-9 && (la - lat).abs() < 1e-9);
        assert_eq!(
            transform(utm, CRS84, a.0, a.1).map(|p| p.0.round()),
            Some(lon.round())
        );
    }
    // the same definition again is the same CRS; another one is refused
    assert_eq!(
        register(
            "http://example.org/crs/test-utm31",
            "+proj=utm +zone=31 +datum=WGS84 +units=m +no_defs",
            false
        ),
        Ok(utm)
    );
    assert!(register("http://example.org/crs/test-utm31", "+proj=merc", false).is_err());
    // built-in, geographic and unreadable definitions are refused
    assert!(register("EPSG:32631", "+proj=utm +zone=31 +datum=WGS84", false).is_err());
    assert!(
        register(
            "http://example.org/crs/test-ll",
            "+proj=longlat +ellps=GRS80",
            false
        )
        .is_err()
    );
    assert!(register("http://example.org/crs/test-bad", "+proj=nonsense", false).is_err());
    // the British National Grid (OSGB 1936, a datum shift by +towgs84)
    let n = register_file(
        r#"{"http://example.org/crs/test-bng": {"proj4": "+proj=tmerc +lat_0=49 +lon_0=-2 +k=0.9996012717 +x_0=400000 +y_0=-100000 +ellps=airy +towgs84=446.448,-125.157,542.06,0.15,0.247,0.842,-20.489 +units=m +no_defs", "axis": "en"}}"#,
    )
    .unwrap();
    assert_eq!(n, 1);
    let bng = lookup("http://example.org/crs/test-bng").unwrap();
    // Greenwich: about 538,900 E, 177,300 N
    let (e, nn) = from_lonlat(bng, 0.0, 51.4779).unwrap();
    assert!(
        (538_000.0..540_000.0).contains(&e) && (176_500.0..178_500.0).contains(&nn),
        "{e} {nn}"
    );
    let (lon, lat) = to_lonlat(bng, e, nn).unwrap();
    assert!(lon.abs() < 1e-7 && (lat - 51.4779).abs() < 1e-7);
    assert!(
        registered()
            .iter()
            .any(|(i, _, _)| i == "http://example.org/crs/test-bng")
    );
    assert!(registry_fingerprint() != 0);
    assert!(
        register_file(r#"{"http://example.org/crs/x": {"proj4": "+proj=merc", "axis": "up"}}"#)
            .is_err()
    );
}

/// With the EPSG table, projected EPSG codes resolve on first use.
#[cfg(feature = "epsg")]
#[test]
fn epsg_codes_resolve() {
    let bng = lookup("http://www.opengis.net/def/crs/EPSG/0/27700").unwrap();
    assert_eq!(lookup("EPSG:27700"), Some(bng));
    let (e, n) = from_lonlat(bng, 0.0, 51.4779).unwrap();
    assert!((538_000.0..540_000.0).contains(&e) && (176_500.0..178_500.0).contains(&n));
    // Lambert-93
    assert!(lookup("urn:ogc:def:crs:EPSG::2154").is_some());
    // geographic codes and unknown ones do not
    assert_eq!(lookup("EPSG:4258"), None);
    assert_eq!(lookup("EPSG:4258"), None);
    assert_eq!(lookup("EPSG:1"), None);
    // and they leave no fingerprint
    assert!(
        !registered().iter().any(|(i, _, _)| i.ends_with("/27700")) || {
            let before = registry_fingerprint();
            lookup("EPSG:3035");
            registry_fingerprint() == before
        }
    );
}

/// The datum handling of proj4 definitions.
#[test]
fn datum_accuracies() {
    use Accuracy::*;
    for (def, want) in [
        ("+proj=utm +zone=32 +datum=WGS84 +units=m", Exact),
        (
            "+proj=utm +zone=32 +ellps=GRS80 +towgs84=0,0,0,0,0,0,0",
            Exact,
        ),
        ("+proj=aea +lat_1=29.5 +lat_2=45.5 +datum=NAD83", Exact),
        ("+proj=laea +lat_0=52 +lon_0=10 +ellps=GRS80", Exact),
        ("+proj=merc +lon_0=0", Exact),
        (
            "+proj=merc +a=6378137 +b=6378137 +nadgrids=@null +wktext +no_defs",
            Exact,
        ),
        ("+proj=tmerc +a=6378137 +rf=298.257222101 +k=0.9996", Exact),
        ("+proj=tmerc +lat_0=49 +lon_0=-2 +datum=OSGB36", Helmert),
        (
            "+proj=sterea +ellps=bessel +towgs84=565.2369,50.0087,465.658,-0.406857,0.350733,-1.87035,4.0812",
            Helmert,
        ),
        (
            "+proj=somerc +ellps=bessel +towgs84=674.374,15.056,405.346",
            Helmert,
        ),
        ("+proj=lcc +ellps=intl +towgs84=0,0,0,0,0,0,0", Helmert),
        (
            "+proj=utm +zone=17 +datum=NAD27 +towgs84=-8,160,176",
            Helmert,
        ),
        (
            "+proj=tmerc +lon_0=-62 +ellps=clrk80 +units=m",
            NoDatumShift,
        ),
        ("+proj=laea +a=6370997 +b=6370997", NoDatumShift),
        ("+proj=merc +R=6371000", NoDatumShift),
    ] {
        assert_eq!(datum_accuracy(def), Ok(want), "{def}");
    }
    let e = datum_accuracy("+proj=utm +zone=17 +datum=NAD27 +units=m").unwrap_err();
    assert!(e.contains("NAD27") && e.contains("grid files"), "{e}");
    let e = datum_accuracy(
        "+proj=nzmg +datum=nzgd49 +towgs84=59.47,-5.04,187.44,0.47,-0.1,1.024,-4.5993 +nadgrids=nzgd2kgrid0005.gsb",
    )
    .unwrap_err();
    assert!(e.contains("grid file nzgd2kgrid0005.gsb"), "{e}");
    let e = datum_accuracy("+proj=tmerc +nadgrids=@a.gsb,b.gsb").unwrap_err();
    assert!(e.contains("grid files a.gsb, b.gsb"), "{e}");
    assert!(accuracy(CRS84) == Exact && accuracy(WEB_MERCATOR) == Exact);
    assert_eq!(approximation(CRS84), None);
}

/// `((lon, lat), (easting, northing))`
#[cfg(feature = "epsg")]
type RefPoint = ((f64, f64), (f64, f64));

/// A projected CRS from the EPSG table against PROJ 9.9: `(lon, lat)` on ETRS89 or
/// RGF93 (taken as WGS 84) and the easting and northing PROJ gives.
#[cfg(feature = "epsg")]
fn check_points(code: &str, points: &[RefPoint], tolerance: f64) {
    let id = lookup(code).unwrap_or_else(|| panic!("{code}: {:?}", refusal(code)));
    for &((lon, lat), (e, n)) in points {
        let (x, y) = from_lonlat(id, lon, lat).unwrap();
        let off = (x - e).hypot(y - n);
        assert!(
            off < tolerance,
            "{code} {lon} {lat}: {x} {y} is {off} m off"
        );
        eprintln!("{code} {lon} {lat}: {off:.3} m from the reference");
        // the round trip, to about a centimetre (the inverse Helmert shift iterates)
        let (lo, la) = to_lonlat(id, x, y).unwrap();
        assert!(
            (lo - lon).abs() < 1e-7 && (la - lat).abs() < 1e-7,
            "{code}: {lo} {la}"
        );
    }
}

/// EPSG codes against reference values. PROJ 9.9 (`cs2cs`, with `PROJ_NETWORK=ON`)
/// gave them, through the national grids where they exist: OSTN15 for the British
/// National Grid and RDNAPTRANS 2018 for RD New.
#[cfg(feature = "epsg")]
#[test]
fn epsg_reference_points() {
    // Lambert-93 and ETRS89 / UTM 32N are on GRS 80 datums: exact to the millimetre
    check_points(
        "EPSG:2154",
        &[((2.3488, 48.8534), (652_216.626, 6_861_681.5))],
        0.005,
    );
    check_points(
        "EPSG:25832",
        &[((8.6821, 50.1109), (477_269.508, 5_551_009.575))],
        0.005,
    );
    for c in ["EPSG:2154", "EPSG:25832"] {
        let id = lookup(c).unwrap();
        assert_eq!(accuracy(id), Accuracy::Exact, "{c}");
        assert_eq!(approximation(id), None, "{c}");
    }
    // the British National Grid shifts OSGB36 by a 7-parameter Helmert
    // transformation: within 5 m of OSTN15 (Greenwich, Edinburgh, Land's End)
    check_points(
        "EPSG:27700",
        &[
            ((0.0, 51.4779), (538_985.228, 177_334.188)),
            ((-3.1883, 55.9533), (325_897.321, 674_001.742)),
            ((-5.7147, 50.0657), (134_266.494, 25_011.147)),
        ],
        5.0,
    );
    // RD New shifts Amersfoort by one too: within 1 m of RDNAPTRANS 2018
    // (Amsterdam, Eindhoven)
    check_points(
        "EPSG:28992",
        &[
            ((4.8924, 52.3731), (121_304.185, 487_362.172)),
            ((5.4697, 51.4416), (160_735.892, 383_614.797)),
        ],
        1.0,
    );
    for c in ["EPSG:27700", "EPSG:28992"] {
        let id = lookup(c).unwrap();
        assert_eq!(accuracy(id), Accuracy::Helmert, "{c}");
        let w = approximation(id).unwrap();
        assert!(w.contains("Helmert") && w.contains(&c[5..]), "{w}");
    }
    assert!(
        approximation(lookup("EPSG:27700").unwrap())
            .unwrap()
            .starts_with("EPSG:27700 (OSGB 1936 / British National Grid)")
    );
    // a definition without a datum shift (Anguilla 1957)
    let id = lookup("EPSG:2000").unwrap();
    assert_eq!(accuracy(id), Accuracy::NoDatumShift);
    // definitions whose shift needs grids are refused, and the reason is kept
    for (c, why) in [
        ("EPSG:26717", "NAD27"),
        ("urn:ogc:def:crs:EPSG::27200", "nzgd2kgrid0005.gsb"),
        ("EPSG:4258", "geographic"),
    ] {
        assert_eq!(lookup(c), None, "{c}");
        let r = refusal(c).unwrap_or_else(|| panic!("{c}"));
        assert!(
            r.contains(why) && r.contains("is not supported"),
            "{c}: {r}"
        );
    }
    assert!(
        refusal("EPSG:26717")
            .unwrap()
            .starts_with("EPSG:26717 (NAD27 / UTM zone 17N) is not supported")
    );
    // codes outside the table, built-in ones and registered ones have no refusal
    for c in ["EPSG:1", "EPSG:4326", "EPSG:32631", "EPSG:27700"] {
        assert_eq!(refusal(c), None, "{c}");
    }
}

/// Every definition of the EPSG table either reads with a known accuracy or is
/// refused for a reason. Prints the counts the docs give.
#[cfg(feature = "epsg")]
#[test]
fn epsg_table_census() {
    let mut counts = std::collections::BTreeMap::<&str, u32>::new();
    for code in 0..=u16::MAX {
        let Some(def) = crs_definitions::from_code(code) else {
            continue;
        };
        let kind = match datum_accuracy(def.proj4) {
            Err(e) => {
                assert!(e.contains("grid file"), "{code}: {e}");
                "refused: grid files"
            }
            Ok(a) => match proj::read(def.proj4) {
                Err(_) if def.proj4.contains("+proj=longlat") => "refused: geographic",
                Err(_) if def.proj4.contains("+proj=geocent") => "refused: geocentric",
                Err(_) => "refused: unreadable",
                Ok(_) => match a {
                    Accuracy::Exact => "exact",
                    Accuracy::Helmert => "Helmert",
                    Accuracy::NoDatumShift => "no datum shift",
                },
            },
        };
        *counts.entry(kind).or_default() += 1;
    }
    eprintln!("EPSG table: {counts:?}");
    assert!(counts["refused: grid files"] > 200);
    assert!(counts["exact"] > 3000 && counts["Helmert"] > 1000);
}

#[test]
fn table() {
    assert_eq!(CRS84.iri(), CRS84_IRI);
    assert!(EPSG_4326.lat_first() && EPSG_4979.lat_first() && !CRS84.lat_first());
    assert_eq!(EPSG_4979.kind(), CrsKind::Geographic3D);
    assert!(!WEB_MERCATOR.is_geographic());
    for id in CrsId::all() {
        assert_eq!(lookup(id.iri()), Some(id));
    }
    assert_eq!(
        CrsRef::from_iri(Some("http://example.org/crs/mars")).iri(),
        "http://example.org/crs/mars"
    );
    assert_eq!(CrsRef::from_iri(None), CrsRef::Known(CRS84));
}

#[test]
fn utm_zones() {
    let z33 = lookup("http://www.opengis.net/def/crs/EPSG/0/32633").unwrap();
    assert_eq!(Some(z33), CrsId::utm(33, false));
    assert_eq!(z33.iri(), "http://www.opengis.net/def/crs/EPSG/0/32633");
    assert_eq!(z33.kind(), CrsKind::Projected);
    assert!(!z33.is_geographic() && !z33.lat_first());
    for a in ["EPSG:32760", "urn:ogc:def:crs:EPSG::32760"] {
        assert_eq!(lookup(a), CrsId::utm(60, true), "{a}");
    }
    assert_eq!(lookup("EPSG:32601"), CrsId::utm(1, false));
    for a in ["EPSG:32600", "EPSG:32661", "EPSG:32700", "EPSG:32761"] {
        assert!(builtin(&normalize(a)).is_none(), "{a}");
    }
    assert_eq!(CrsId::utm(0, false), None);
    assert_eq!(CrsId::utm(61, true), None);
    assert_eq!(CrsId::all().count(), 126);
}

/// Forward and inverse UTM against published values and the WGS 84 meridian arc.
#[test]
#[cfg(feature = "geo")]
fn utm_reference_points() {
    // GeographicLib's GeoConvert documentation: 33.3°N 44.4°E is 38n 444140.54
    // 3684706.36 (to the centimetre it prints)
    let z38 = CrsId::utm(38, false).unwrap();
    let (x, y) = from_lonlat(z38, 44.4, 33.3).unwrap();
    assert!((x - 444_140.54).abs() < 0.005, "{x}");
    assert!((y - 3_684_706.36).abs() < 0.005, "{y}");
    // on the central meridian the northing is 0.9996 times the meridian arc from the
    // equator (the WGS 84 geodesic from 0°N to 50°N along it)
    let arc = crate::ops::distance::geodesic(
        georust::Coord { x: 3.0, y: 0.0 },
        georust::Coord { x: 3.0, y: 50.0 },
    );
    let z31 = CrsId::utm(31, false).unwrap();
    let (x, y) = from_lonlat(z31, 3.0, 50.0).unwrap();
    assert!((x - 500_000.0).abs() < 1e-6, "{x}");
    assert!((y - 0.9996 * arc).abs() < 0.001, "{y} {arc}");
    // the southern zones: a false northing of 10,000 km, mirrored
    let s31 = CrsId::utm(31, true).unwrap();
    let (xs, ys) = from_lonlat(s31, 5.5, -50.0).unwrap();
    let (xn, yn) = from_lonlat(z31, 5.5, 50.0).unwrap();
    assert!((xs - xn).abs() < 1e-6 && (ys - (10_000_000.0 - yn)).abs() < 1e-6);
    // round trips stay under a micrometre, in the zone and well beyond it
    for (lon, lat) in [
        (44.4, 33.3),
        (39.0, 0.0),
        (47.9, 84.0),
        (36.1, -79.9),
        (50.0, 10.0),
        (25.0, -45.0),
    ] {
        for south in [false, true] {
            let z = CrsId::utm(38, south).unwrap();
            let (x, y) = from_lonlat(z, lon, lat).unwrap();
            let (lon2, lat2) = to_lonlat(z, x, y).unwrap();
            let (x2, y2) = from_lonlat(z, lon2, lat2).unwrap();
            assert!(
                (x - x2).abs() < 1e-6 && (y - y2).abs() < 1e-6,
                "{lon} {lat}: {x2} {y2}"
            );
            assert!((lon - lon2).abs() < 1e-11 && (lat - lat2).abs() < 1e-11);
        }
    }
    // far from the central meridian there are no coordinates
    assert!(from_lonlat(z38, 45.0 + 61.0, 0.0).is_none());
    assert!(from_lonlat(z38, -135.0, 0.0).is_none());
    // between UTM and the other CRSs
    let (x, y) = transform(EPSG_4326, z38, 44.4, 33.3).unwrap();
    let (mx, my) = transform(z38, WEB_MERCATOR, x, y).unwrap();
    let (lon, lat) = to_lonlat(WEB_MERCATOR, mx, my).unwrap();
    assert!((lon - 44.4).abs() < 1e-9 && (lat - 33.3).abs() < 1e-9);
    let (x2, y2) = transform(z38, CrsId::utm(37, false).unwrap(), x, y).unwrap();
    assert!(x2 > 500_000.0 && (y2 - y).abs() > 1.0);
}

/// A UTM box in longitude/latitude holds every point of the box, although its edges
/// curve (a parallel bulges between the corners).
#[test]
fn utm_boxes_in_lonlat() {
    let z = CrsId::utm(32, false).unwrap();
    let b = [200_000.0, 5_000_000.0, 800_000.0, 6_000_000.0];
    let ll = box_to_lonlat(z, b).unwrap();
    let corners = [
        to_lonlat(z, b[0], b[1]).unwrap(),
        to_lonlat(z, b[2], b[3]).unwrap(),
    ];
    // the corners alone would miss the bulge of the northern edge
    assert!(ll[3] > corners[1].1 + 0.01, "{ll:?} {corners:?}");
    for i in 0..=20 {
        for j in 0..=20 {
            let x = b[0] + (b[2] - b[0]) * f64::from(i) / 20.0;
            let y = b[1] + (b[3] - b[1]) * f64::from(j) / 20.0;
            let (lon, lat) = to_lonlat(z, x, y).unwrap();
            assert!(
                lon >= ll[0] && lon <= ll[2] && lat >= ll[1] && lat <= ll[3],
                "{x} {y}: {lon} {lat} outside {ll:?}"
            );
        }
    }
}

#[test]
fn web_mercator() {
    // the half circumference of the WGS 84 equator, and the latitude where the
    // square Web Mercator world ends
    let (x, y) = from_lonlat(WEB_MERCATOR, 180.0, 0.0).unwrap();
    assert!((x - 20_037_508.342_789_244).abs() < 1e-6 && y.abs() < 1e-9);
    let (_, y) = from_lonlat(WEB_MERCATOR, 0.0, 85.051_128_779_806_59).unwrap();
    assert!((y - 20_037_508.342_789_244).abs() < 1e-3, "{y}");
    let (lon, lat) = to_lonlat(WEB_MERCATOR, x, y).unwrap();
    assert!((lon - 180.0).abs() < 1e-9 && (lat - 85.051_128_779_806_59).abs() < 1e-9);
    assert!(from_lonlat(WEB_MERCATOR, 0.0, 90.0).is_none());
    let (x, y) = transform(EPSG_4326, WEB_MERCATOR, 2.3522, 48.8566).unwrap();
    let (lon, lat) = transform(WEB_MERCATOR, CRS84, x, y).unwrap();
    assert!((lon - 2.3522).abs() < 1e-9 && (lat - 48.8566).abs() < 1e-9);
    assert_eq!(transform(EPSG_4326, CRS84, 1.0, 2.0), Some((1.0, 2.0)));
}
