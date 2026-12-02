use super::*;

#[test]
fn the_glow_is_strongest_at_its_centre_and_gone_at_its_edge() {
    let size = iced::Size::new(800.0, 600.0);
    let (w, h) = (100, 75);
    let px = render(w, h, size, true, 0..h);
    let at = |x: u32, y: u32| &px[((y * w + x) * 4) as usize..][..4];
    assert_eq!(px.len(), (w * h * 4) as usize);
    // Near the violet centre the colour is far from Near-Black; mid-left, away from every glow, it is close.
    let base = [0x0B, 0x0B, 0x10];
    let near = |p: &[u8]| p[..3].iter().zip(base).map(|(a, b)| a.abs_diff(b) as u32).sum::<u32>();
    assert!(near(at(1, 0)) > 30, "{:?}", at(1, 0));
    assert!(near(at(w / 2, h - 1)) < near(at(1, 0)));
    assert_eq!(at(1, 0)[3], 255);
}

#[test]
fn the_strips_tile_the_window_and_join_into_the_whole_bitmap() {
    for (w, h) in [(800.0, 600.0), (1.0, 1.0), (3.0, 500.0), (1000.0, 7.0)] {
        let size = iced::Size::new(w, h);
        let strips = strips(size, true);
        assert!(
            !strips.is_empty() && strips.len() <= STRIPS as usize,
            "{w}x{h}: {}",
            strips.len()
        );
        let mut y = 0.0;
        for (rect, _) in strips.iter() {
            assert!(
                (rect.y - y).abs() < 1e-3 && rect.width == w,
                "{w}x{h}: contiguous, full width"
            );
            y = rect.y + rect.height;
        }
        assert!((y - h).abs() < 1e-3, "{w}x{h}: ends at the bottom edge, not {y}");
    }
    // Strips are cut from one bitmap: the rows of a strip are the same pixels as in the whole.
    let size = iced::Size::new(80.0, 64.0);
    let (w, h) = (10u32, 8u32);
    let whole = render(w, h, size, false, 0..h);
    let part = render(w, h, size, false, 2..5);
    assert_eq!(part, whole[(2 * w * 4) as usize..(5 * w * 4) as usize]);
}

#[test]
fn light_is_lighter_than_dark_and_both_keep_their_base_away_from_the_glows() {
    let size = iced::Size::new(800.0, 600.0);
    let (w, h) = (100u32, 75u32);
    let (dark, light) = (render(w, h, size, true, 0..h), render(w, h, size, false, 0..h));
    let mid = ((h - 1) * w + w / 2) as usize * 4;
    assert!(
        light[mid] > 200 && dark[mid] < 40,
        "{:?} {:?}",
        &light[mid..mid + 3],
        &dark[mid..mid + 3]
    );
    assert!(
        light.iter().step_by(4).map(|&v| u64::from(v)).sum::<u64>()
            > dark.iter().step_by(4).map(|&v| u64::from(v)).sum::<u64>()
    );
}

#[test]
fn drawing_keeps_the_strips_for_fades_and_redoes_them_only_when_the_size_or_theme_changes() {
    use crate::motion::tests::{BACKDROP, Rig, brand_dark, brand_light};
    let _lock = BACKDROP.lock().unwrap_or_else(PoisonError::into_inner);
    let (dark, light) = (brand_dark(), brand_light());
    let size = iced::Size::new(160.0, 96.0);
    let mut rig = Rig::<()>::new(
        iced::widget::canvas(Backdrop)
            .width(iced::Length::Fill)
            .height(iced::Length::Fill),
        size,
    );
    let wall = rig.pixels(&dark);
    let first = current().expect("drawn once");
    assert!(
        wall.at(80, 95).iter().all(|&c| c < 90),
        "a dark backdrop: {:?}",
        wall.at(80, 95)
    );
    assert!(wall.at(2, 1) != wall.at(80, 95), "a glow lights the top-left corner");
    rig.pixels(&dark);
    assert!(
        Arc::ptr_eq(&first, &current().unwrap()),
        "the same size and theme reuse the drawing"
    );
    let bright = rig.pixels(&light);
    assert!(!Arc::ptr_eq(&first, &current().unwrap()), "a new theme is drawn again");
    assert!(
        bright.at(80, 95).iter().all(|&c| c > 150),
        "a light backdrop: {:?}",
        bright.at(80, 95)
    );
}

/// The bitmap work per resize step stays far inside a frame: a generous bound, so only a blow-up fails it.
#[test]
fn rendering_a_full_hd_bitmap_stays_cheap() {
    let size = iced::Size::new(1920.0, 1080.0);
    let t = std::time::Instant::now();
    for _ in 0..3 {
        std::hint::black_box(render(240, 135, size, true, 0..135));
    }
    assert!(
        t.elapsed() / 3 < std::time::Duration::from_secs(2),
        "{:?} each",
        t.elapsed() / 3
    );
}
