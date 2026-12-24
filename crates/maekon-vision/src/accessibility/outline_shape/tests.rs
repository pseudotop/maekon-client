use super::*;

fn area(left: i32, top: i32, width: i32, height: i32) -> Area {
    Area {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

/// `#` dark, `o` light, `.` the hole.
fn drawn(picture: &Picture) -> Vec<String> {
    let letter = |pixel: &u32| match *pixel {
        DARK => '#',
        LIGHT => 'o',
        CLEAR => '.',
        _ => '?',
    };
    let rows = picture.pixels.chunks(picture.width as usize);
    rows.map(|row| row.iter().map(letter).collect()).collect()
}

#[test]
fn the_frame_lies_around_the_cell_and_leaves_it_open() {
    let picture = picture(area(100, 50, 5, 2), 96).unwrap();
    assert_eq!((picture.left, picture.top), (96, 46));
    assert_eq!((picture.width, picture.height), (13, 10));
    assert_eq!(
        drawn(&picture),
        [
            "ooooooooooooo",
            "ooooooooooooo",
            "oo#########oo",
            "oo#########oo",
            "oo##.....##oo",
            "oo##.....##oo",
            "oo#########oo",
            "oo#########oo",
            "ooooooooooooo",
            "ooooooooooooo",
        ]
    );
}

#[test]
fn the_frame_grows_with_the_scale_and_the_hole_does_not() {
    let rim = |dpi| {
        let picture = picture(area(0, 0, 30, 20), dpi)?;
        let hole = picture.pixels.iter().filter(|pixel| **pixel == CLEAR);
        assert_eq!(hole.count(), 600, "{dpi}");
        assert_eq!(picture.width - 30, picture.height - 20, "{dpi}");
        Some(-picture.left)
    };
    let rims = [24, 71, 72, 96, 119, 120, 144, 192, 960].map(rim);
    let expected = [2, 2, 4, 4, 4, 6, 6, 8, 40];
    assert_eq!(rims, expected.map(Some));
    for no_scale in [0, 23, 984, i32::MAX as u32, u32::MAX] {
        assert_eq!(rim(no_scale), None, "{no_scale}");
    }
}

#[test]
fn only_the_area_of_a_cell_is_outlined() {
    let outlined = |area| picture(area, 96).is_some();
    assert!(outlined(area(-1_900, -20, 1, 1)));
    assert!(outlined(area(0, 0, 2_048, 1)) && outlined(area(0, 0, 1, 2_048)));
    for (width, height) in [(0, 9), (9, 0), (-1, 9), (9, -1), (2_049, 9), (9, 2_049)] {
        assert!(!outlined(area(0, 0, width, height)), "{width} x {height}");
    }
    let whole = Area {
        left: i32::MIN,
        top: 0,
        right: i32::MAX,
        bottom: 9,
    };
    assert!(!outlined(whole));
    for (left, top) in [(i32::MIN, 0), (0, i32::MIN)] {
        assert!(!outlined(area(left, top, 9, 9)));
    }
}
