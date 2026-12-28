use eframe::{egui, icon_data};

pub(super) const CYAN: egui::Color32 = egui::Color32::from_rgb(79, 228, 236);
pub(super) const ORANGE: egui::Color32 = egui::Color32::from_rgb(255, 166, 82);
pub(super) const GRAPHITE: egui::Color32 = egui::Color32::from_rgb(12, 14, 17);
pub(super) const SURFACE: egui::Color32 = egui::Color32::from_rgb(19, 22, 27);
pub(super) const RAISED: egui::Color32 = egui::Color32::from_rgb(29, 34, 41);

pub fn logo() -> Result<egui::IconData, Box<dyn std::error::Error + Send + Sync>> {
    Ok(icon_data::from_png_bytes(include_bytes!(
        "../../assets/brand/loopforge.png"
    ))?)
}

pub fn window_icon(logo: &egui::IconData) -> egui::IconData {
    // The infinity mark sits at (442, 553) in the original artwork.
    const SIDE: usize = 352;
    const LEFT: usize = 266;
    const TOP: usize = 377;
    let rgba = logo
        .rgba
        .chunks_exact(logo.width as usize * 4)
        .skip(TOP)
        .take(SIDE)
        .flat_map(|row| row[LEFT * 4..(LEFT + SIDE) * 4].iter().copied())
        .collect();
    egui::IconData {
        rgba,
        width: SIDE as u32,
        height: SIDE as u32,
    }
}

pub(super) fn wordmark(texture: &egui::TextureHandle) -> egui::Image<'_> {
    let [width, height] = texture.size().map(|pixels| pixels as f32);
    let uv = egui::Rect::from_min_max(
        egui::pos2(145.0 / width, 460.0 / height),
        egui::pos2(1410.0 / width, 646.0 / height),
    );
    let size = egui::vec2(203.0, 30.0);
    egui::Image::new((texture.id(), size))
        .fit_to_exact_size(size)
        .uv(uv)
        .alt_text("Loopforge")
}

pub(super) fn apply(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "Oxanium".into(),
        egui::FontData::from_static(include_bytes!("../../assets/brand/Oxanium-Medium.ttf")).into(),
    );
    fonts
        .families
        .entry(egui::FontFamily::Proportional)
        .or_default()
        .insert(0, "Oxanium".into());
    ctx.set_fonts(fonts);

    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = GRAPHITE;
    visuals.window_fill = SURFACE;
    visuals.widgets.inactive.bg_fill = RAISED;
    visuals.widgets.hovered.bg_fill = egui::Color32::from_rgb(42, 49, 56);
    visuals.selection.bg_fill = egui::Color32::from_rgb(22, 69, 76);
    visuals.selection.stroke.color = CYAN;
    visuals.warn_fg_color = ORANGE;
    ctx.set_visuals(visuals);
    ctx.style_mut_of(egui::Theme::Dark, |style| {
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(10.0, 5.0);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_artwork_provides_a_square_window_icon() {
        let artwork = logo().unwrap();
        assert_eq!([artwork.width, artwork.height], [1536, 1024]);
        let icon = window_icon(&artwork);
        assert_eq!(icon.width, icon.height);
        assert_eq!(icon.rgba.len(), (icon.width * icon.height * 4) as usize);
    }
}
