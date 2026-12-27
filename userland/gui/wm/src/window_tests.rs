use super::*;

/// A surface whose rows hold the given alphas, each pixel grey at its alpha.
fn alphas(rows: &[&[u8]]) -> Surface {
    let width = u32::try_from(rows[0].len()).expect("a width");
    let height = u32::try_from(rows.len()).expect("a height");
    let mut surface = Surface::new(width, height).expect("a surface");
    for (y, alphas) in (0..height).zip(rows) {
        let (_, row) = surface.row_span_mut(y, 0, width).expect("a row");
        for (pixel, &a) in row.iter_mut().zip(alphas.iter()) {
            *pixel = Pixel {
                r: a,
                g: a,
                b: a,
                a,
            };
        }
    }
    surface
}

/// A client's frame holding the given alphas.
fn presented(rows: &[&[u8]]) -> ClientFrame {
    let picture = alphas(rows);
    let shape = crate::tests::mode(picture.width(), picture.height());
    let (frame, _) = crate::tests::client_frame(&picture, &shape);
    ClientFrame::new(frame, &shape).expect("a whole frame")
}

fn region(rect: Option<Rect>) -> Region {
    let mut region = Region::new();
    if let Some(rect) = rect {
        region.add(rect);
    }
    region
}

#[test]
fn each_row_is_boxed_where_it_is_not_opaque() {
    let rows: [&[u8]; 6] = [
        &[255, 255, 255, 255, 255, 255],
        &[128, 128, 128, 128, 128, 128],
        &[255, 255, 0, 0, 255, 255],
        &[255, 64, 0, 0, 200, 255],
        &[255, 255, 255, 255, 255, 0],
        &[0, 255, 255, 255, 255, 9],
    ];
    let content = Content::Own(alphas(&rows));
    let expected: [Option<Rect>; 6] = [
        None,
        Some(Rect::new(0, 1, 6, 1)),
        Some(Rect::new(2, 2, 2, 1)),
        Some(Rect::new(1, 3, 4, 1)),
        Some(Rect::new(5, 4, 1, 1)),
        Some(Rect::new(0, 5, 6, 1)),
    ];
    for (y, transparent) in (0..6).zip(expected) {
        let mut seen = Region::new();
        content.note_transparent(Rect::new(0, y, 6, 1), &mut seen);
        assert_eq!(seen, region(transparent), "row {y}");
    }
}

#[test]
fn a_window_is_opaque_only_while_tracked_and_wholly_painted() {
    let mut window = Window::new(
        WindowId(1),
        Point::ORIGIN,
        alphas(&[&[255, 255], &[255, 255]]),
    );
    assert_eq!(
        window.is_opaque(),
        None,
        "nothing is known until it is tracked"
    );
    window.track_transparency();
    assert_eq!(window.is_opaque(), Some(true));

    let show = |window: &mut Window, alphas: &[&[u8]]| {
        window
            .show_frame(presented(alphas), &Region::new())
            .expect("held where it lies")
    };
    assert!(show(&mut window, &[&[255, 255, 0], &[255, 255, 0]]));
    window.content_changed(Rect::new(0, 0, 3, 2));
    assert_eq!(
        window.is_opaque(),
        Some(false),
        "the column the client left unpainted is clear"
    );
    assert!(!show(&mut window, &[&[255, 255, 255], &[255, 255, 255]]));
    window.content_changed(Rect::new(2, 0, 1, 2));
    assert_eq!(window.is_opaque(), Some(true));

    assert!(!show(&mut window, &[&[255, 255, 255], &[255, 128, 255]]));
    window.content_changed(Rect::new(1, 1, 1, 1));
    assert_eq!(
        window.is_opaque(),
        Some(false),
        "a rewrite is read again where it landed"
    );

    // Believed opaque until it is laid, a frame is searched whole where it was
    // found not to be.
    assert!(!show(&mut window, &[&[255, 255, 255], &[255, 255, 255]]));
    window.content_changed(Rect::new(0, 0, 3, 2));
    assert!(!show(&mut window, &[&[255, 255, 255], &[255, 255, 7]]));
    assert_eq!(window.is_opaque(), Some(true));
    window.retrack_transparency();
    assert_eq!(window.is_opaque(), Some(false));

    window.forget_transparency();
    assert_eq!(window.is_opaque(), None);
}

/// Every way a row's client pixels are read answers a client's frame as it does
/// the same pixels painted by the embedder, whole and in part.
#[test]
fn a_client_s_row_reads_as_the_same_pixels_painted() {
    let rows: [&[u8]; 1] = [&[255, 255, 9, 0, 255, 255, 255, 128]];
    let painted = Content::Own(alphas(&rows));
    let client = Content::Client(presented(&rows));
    let order = ChannelOrder::Bgra;
    for (from, to) in [(0, 8), (0, 2), (2, 4), (4, 7), (5, 99), (9, 12)] {
        let (own, frame) = (
            painted.row(0).within(from..to),
            client.row(0).within(from..to),
        );
        assert_eq!((own.len(), own.is_empty()), (frame.len(), frame.is_empty()));
        assert_eq!(own.leading_opaque(), frame.leading_opaque());
        assert_eq!(own.leading_translucent(), frame.leading_translucent());
        assert_eq!(own.translucent_ends(), frame.translucent_ends());
        assert_eq!(own.pixel(1), frame.pixel(1));
        let read = |row: ClientRow<'_>| {
            let mut out = [Pixel::TRANSPARENT; 6];
            (row.read(&mut out), out)
        };
        assert_eq!(read(own), read(frame));
        let blended = |row: ClientRow<'_>| {
            let mut dst = [Color::rgb(40, 80, 120).premultiply(); 5];
            let dither = DitherRow::at(3);
            (row.blend_into(&mut dst, 2, 1, 200, dither), dst)
        };
        assert_eq!(blended(own), blended(frame), "{from}..{to}");
        let opaque = |row: ClientRow<'_>| {
            let run = row.within(0..row.leading_opaque());
            let mut laid = [Pixel::TRANSPARENT; 8];
            run.lay_opaque(&mut laid);
            let mut bytes = [0u8; 32];
            (laid, run.encode_opaque(order, &mut bytes), bytes)
        };
        assert_eq!(opaque(own), opaque(frame));
    }
}
