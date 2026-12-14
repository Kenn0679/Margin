//! Private DirectWrite font collection and custom fallback for bundled Inter (400/500/600/700)
//! and JetBrains Mono (400) loaded from `node_modules/@fontsource` WOFF2 subsets at build time.
//!
//! Why the prototype (`spikes/native`) rendered Segoe UI instead of Inter:
//! The prototype assumed `@fontsource/inter` stripped OpenType `nameID 16` (Typographic Family
//! Name) and passed Win32 family names `"Inter Medium"` / `"Inter SemiBold"` to DirectWrite.
//! In fact, `@fontsource/inter` retains `nameID 16 = "Inter"` for all weights (400/500/600/700).
//! `CreateFontCollectionFromFontSet` indexes faces by typographic/WWS family `"Inter"`, so
//! looking up `"Inter Medium"` or `"Inter SemiBold"` failed to match anything in the private
//! collections and DirectWrite silently fell back to the system fallback (Segoe UI) for both
//! Latin and Vietnamese runs. Always addressing the family as `"Inter"` (and `"JetBrains Mono"`)
//! with the requested `DWRITE_FONT_WEIGHT` fixes both Latin and subset fallback resolution.

use std::ffi::c_void;
use std::ptr;

use windows::core::{w, Interface, Result, PCWSTR};
use windows::Win32::Foundation::BOOL;
use windows::Win32::Graphics::DirectWrite::{
    IDWriteFactory5, IDWriteFontCollection1, IDWriteFontFallback,
    IDWriteFontFileLoader, IDWriteInMemoryFontFileLoader, IDWriteInlineObject,
    IDWriteLocalizedStrings, IDWriteTextFormat, IDWriteTextFormat1, IDWriteTextLayout, IDWriteTextLayout1,
    IDWriteTypography, DWRITE_CONTAINER_TYPE_WOFF2, DWRITE_FONT_FEATURE,
    DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT, DWRITE_LINE_SPACING_METHOD_UNIFORM, DWRITE_PARAGRAPH_ALIGNMENT,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_FAR,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_METRICS,
    DWRITE_TEXT_RANGE, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_UNICODE_RANGE, DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP,
};

use crate::ui::tokens::{FontFamily, TypeStyle};

// Embedded WOFF2 subsets from node_modules/@fontsource (no downloads, no filesystem dependency).
const INTER_LATIN_400: &[u8] =
    include_bytes!("../../../node_modules/@fontsource/inter/files/inter-latin-400-normal.woff2");
const INTER_LATIN_500: &[u8] =
    include_bytes!("../../../node_modules/@fontsource/inter/files/inter-latin-500-normal.woff2");
const INTER_LATIN_600: &[u8] =
    include_bytes!("../../../node_modules/@fontsource/inter/files/inter-latin-600-normal.woff2");
const INTER_LATIN_700: &[u8] =
    include_bytes!("../../../node_modules/@fontsource/inter/files/inter-latin-700-normal.woff2");

const INTER_LATIN_EXT_400: &[u8] = include_bytes!(
    "../../../node_modules/@fontsource/inter/files/inter-latin-ext-400-normal.woff2"
);
const INTER_LATIN_EXT_500: &[u8] = include_bytes!(
    "../../../node_modules/@fontsource/inter/files/inter-latin-ext-500-normal.woff2"
);
const INTER_LATIN_EXT_600: &[u8] = include_bytes!(
    "../../../node_modules/@fontsource/inter/files/inter-latin-ext-600-normal.woff2"
);
const INTER_LATIN_EXT_700: &[u8] = include_bytes!(
    "../../../node_modules/@fontsource/inter/files/inter-latin-ext-700-normal.woff2"
);

const INTER_VIET_400: &[u8] = include_bytes!(
    "../../../node_modules/@fontsource/inter/files/inter-vietnamese-400-normal.woff2"
);
const INTER_VIET_500: &[u8] = include_bytes!(
    "../../../node_modules/@fontsource/inter/files/inter-vietnamese-500-normal.woff2"
);
const INTER_VIET_600: &[u8] = include_bytes!(
    "../../../node_modules/@fontsource/inter/files/inter-vietnamese-600-normal.woff2"
);
const INTER_VIET_700: &[u8] = include_bytes!(
    "../../../node_modules/@fontsource/inter/files/inter-vietnamese-700-normal.woff2"
);

const JBMONO_LATIN_400: &[u8] = include_bytes!(
    "../../../node_modules/@fontsource/jetbrains-mono/files/jetbrains-mono-latin-400-normal.woff2"
);
const JBMONO_LATIN_EXT_400: &[u8] = include_bytes!(
    "../../../node_modules/@fontsource/jetbrains-mono/files/jetbrains-mono-latin-ext-400-normal.woff2"
);
const JBMONO_VIET_400: &[u8] = include_bytes!(
    "../../../node_modules/@fontsource/jetbrains-mono/files/jetbrains-mono-vietnamese-400-normal.woff2"
);

/// Horizontal text alignment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TextAlign {
    #[default]
    Start,
    Center,
    End,
}

impl TextAlign {
    fn to_dwrite(self) -> DWRITE_TEXT_ALIGNMENT {
        match self {
            Self::Start => DWRITE_TEXT_ALIGNMENT_LEADING,
            Self::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
            Self::End => DWRITE_TEXT_ALIGNMENT_TRAILING,
        }
    }
}

/// Vertical paragraph alignment within a layout box.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum VertAlign {
    #[default]
    Top,
    Center,
    Bottom,
}

impl VertAlign {
    fn to_dwrite(self) -> DWRITE_PARAGRAPH_ALIGNMENT {
        match self {
            Self::Top => DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
            Self::Center => DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            Self::Bottom => DWRITE_PARAGRAPH_ALIGNMENT_FAR,
        }
    }
}

/// Layout options for creating a DirectWrite `IDWriteTextLayout`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextOptions {
    pub align: TextAlign,
    pub valign: VertAlign,
    pub ellipsis: bool,
    pub wrap: bool,
    pub strikethrough: bool,
    pub tracking: f32,
    /// When `true`, forces exact uniform line height `style.size * style.line_height`
    /// (useful for large display numerals like the 72px clock matching CSS `line-height: 1`).
    pub exact_line_height: bool,
}

impl Default for TextOptions {
    fn default() -> Self {
        Self {
            align: TextAlign::Start,
            valign: VertAlign::Top,
            ellipsis: false,
            wrap: false,
            strikethrough: false,
            tracking: 0.0,
            exact_line_height: false,
        }
    }
}

impl TextOptions {
    pub const fn single_line() -> Self {
        Self {
            align: TextAlign::Start,
            valign: VertAlign::Center,
            ellipsis: true,
            wrap: false,
            strikethrough: false,
            tracking: 0.0,
            exact_line_height: false,
        }
    }
}

/// Private DirectWrite font collections + custom subset fallback chains for Inter and JetBrains Mono.
pub struct FontBank {
    dwrite: IDWriteFactory5,
    loader: IDWriteInMemoryFontFileLoader,
    latin_collection: IDWriteFontCollection1,
    _latin_ext_collection: IDWriteFontCollection1,
    _viet_collection: IDWriteFontCollection1,
    inter_fallback: IDWriteFontFallback,
    mono_fallback: IDWriteFontFallback,
    tnum_typography: IDWriteTypography,
}

impl FontBank {
    pub fn new(dwrite: IDWriteFactory5) -> Result<Self> {
        unsafe {
            let loader = dwrite.CreateInMemoryFontFileLoader()?;
            let loader_base: IDWriteFontFileLoader = loader.cast()?;
            dwrite.RegisterFontFileLoader(&loader_base)?;

            let result = (|| -> Result<Self> {
                // Separate collections per unicode subset prevent DirectWrite from colliding on
                // identical (family, weight) pairs; custom IDWriteFontFallback chains them so a
                // single text run seamlessly draws latin -> vietnamese -> latin-ext -> system.
                let latin_collection = build_woff2_collection(
                    &dwrite,
                    &loader,
                    &[
                        INTER_LATIN_400,
                        INTER_LATIN_500,
                        INTER_LATIN_600,
                        INTER_LATIN_700,
                        JBMONO_LATIN_400,
                    ],
                )?;
                let latin_ext_collection = build_woff2_collection(
                    &dwrite,
                    &loader,
                    &[
                        INTER_LATIN_EXT_400,
                        INTER_LATIN_EXT_500,
                        INTER_LATIN_EXT_600,
                        INTER_LATIN_EXT_700,
                        JBMONO_LATIN_EXT_400,
                    ],
                )?;
                let viet_collection = build_woff2_collection(
                    &dwrite,
                    &loader,
                    &[
                        INTER_VIET_400,
                        INTER_VIET_500,
                        INTER_VIET_600,
                        INTER_VIET_700,
                        JBMONO_VIET_400,
                    ],
                )?;

                let inter_fallback = build_subset_fallback(
                    &dwrite,
                    &viet_collection,
                    &latin_ext_collection,
                    w!("Inter"),
                )?;
                let mono_fallback = build_subset_fallback(
                    &dwrite,
                    &viet_collection,
                    &latin_ext_collection,
                    w!("JetBrains Mono"),
                )?;

                let tnum_typography = dwrite.CreateTypography()?;
                tnum_typography.AddFontFeature(DWRITE_FONT_FEATURE {
                    nameTag: DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
                    parameter: 1,
                })?;

                Ok(Self {
                    dwrite: dwrite.clone(),
                    loader: loader.clone(),
                    latin_collection,
                    _latin_ext_collection: latin_ext_collection,
                    _viet_collection: viet_collection,
                    inter_fallback,
                    mono_fallback,
                    tnum_typography,
                })
            })();

            if result.is_err() {
                let _ = dwrite.UnregisterFontFileLoader(&loader_base);
            }
            result
        }
    }

    /// One glyph of the Windows icon font: Segoe Fluent Icons, or Segoe MDL2
    /// Assets (same code points) on Windows 10.
    pub fn glyph_layout(&self, glyph: char, size: f32, width: f32, height: f32) -> Result<IDWriteTextLayout> {
        unsafe {
            let mut system = None;
            self.dwrite.cast::<windows::Win32::Graphics::DirectWrite::IDWriteFactory>()?.GetSystemFontCollection(&mut system, false)?;
            let (mut index, mut fluent) = (0, windows::Win32::Foundation::BOOL(0));
            if let Some(system) = &system {
                system.FindFamilyName(w!("Segoe Fluent Icons"), &mut index, &mut fluent)?;
            }
            let family = if fluent.as_bool() { w!("Segoe Fluent Icons") } else { w!("Segoe MDL2 Assets") };
            let format = self.dwrite.CreateTextFormat(family, None, DWRITE_FONT_WEIGHT(400),
                DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("en-US"))?;
            format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
            format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            let mut units = [0u16; 2];
            self.dwrite.CreateTextLayout(glyph.encode_utf16(&mut units), &format, width, height)
        }
    }

    pub fn create_format(&self, style: TypeStyle, opts: TextOptions) -> Result<IDWriteTextFormat> {
        let (family, fallback) = match style.family {
            FontFamily::Inter => (w!("Inter"), &self.inter_fallback),
            FontFamily::JetBrainsMono => (w!("JetBrains Mono"), &self.mono_fallback),
        };
        let weight = DWRITE_FONT_WEIGHT(style.weight.as_u32() as i32);

        unsafe {
            let fmt = self.dwrite.CreateTextFormat(
                family,
                &self.latin_collection,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                style.size,
                w!("en-US"),
            )?;
            fmt.SetTextAlignment(opts.align.to_dwrite())?;
            fmt.SetParagraphAlignment(opts.valign.to_dwrite())?;
            fmt.SetWordWrapping(if opts.wrap {
                DWRITE_WORD_WRAPPING_WRAP
            } else {
                DWRITE_WORD_WRAPPING_NO_WRAP
            })?;

            if opts.exact_line_height {
                let line_h = (style.size * style.line_height).max(1.0);
                // Baseline ratio ~0.82 aligns Inter display numerals cleanly inside the box.
                fmt.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, line_h, line_h * 0.82)?;
            }

            let fmt1: IDWriteTextFormat1 = fmt.cast()?;
            fmt1.SetFontFallback(fallback)?;

            if opts.ellipsis {
                let sign: IDWriteInlineObject = self.dwrite.CreateEllipsisTrimmingSign(&fmt)?;
                let trimming = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                fmt.SetTrimming(&trimming, &sign)?;
            }

            Ok(fmt)
        }
    }

    pub fn create_layout(
        &self,
        text: &str,
        style: TypeStyle,
        opts: TextOptions,
        max_width: f32,
        max_height: f32,
    ) -> Result<IDWriteTextLayout> {
        let fmt = self.create_format(style, opts)?;
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let layout = self.dwrite.CreateTextLayout(
                &wide,
                &fmt,
                max_width.max(0.0),
                max_height.max(0.0),
            )?;
            if !wide.is_empty() {
                let range = DWRITE_TEXT_RANGE {
                    startPosition: 0,
                    length: wide.len() as u32,
                };
                if opts.tracking != 0.0 {
                    layout.cast::<IDWriteTextLayout1>()?.SetCharacterSpacing(
                        0.0,
                        opts.tracking,
                        0.0,
                        range,
                    )?;
                }
                if style.tabular_nums {
                    layout.SetTypography(&self.tnum_typography, range)?;
                }
                if opts.strikethrough {
                    layout.SetStrikethrough(true, range)?;
                }
            }
            Ok(layout)
        }
    }

    pub fn measure(
        &self,
        text: &str,
        style: TypeStyle,
        opts: TextOptions,
        max_width: f32,
        max_height: f32,
    ) -> Result<(f32, f32)> {
        let layout = self.create_layout(text, style, opts, max_width, max_height)?;
        let mut metrics = DWRITE_TEXT_METRICS::default();
        unsafe {
            layout.GetMetrics(&mut metrics)?;
        }
        Ok((metrics.widthIncludingTrailingWhitespace, metrics.height))
    }
}

impl Drop for FontBank {
    fn drop(&mut self) {
        unsafe {
            if let Ok(base) = self.loader.cast::<IDWriteFontFileLoader>() {
                let _ = self.dwrite.UnregisterFontFileLoader(&base);
            }
        }
    }
}

unsafe fn build_woff2_collection(
    dwrite: &IDWriteFactory5,
    loader: &IDWriteInMemoryFontFileLoader,
    woff2_blobs: &[&[u8]],
) -> Result<IDWriteFontCollection1> {
    let builder = dwrite.CreateFontSetBuilder()?;
    for blob in woff2_blobs {
        let stream = dwrite.UnpackFontFile(
            DWRITE_CONTAINER_TYPE_WOFF2,
            blob.as_ptr().cast(),
            blob.len() as u32,
        )?;
        let size = stream.GetFileSize()?;
        let mut frag_start: *mut c_void = ptr::null_mut();
        let mut frag_ctx: *mut c_void = ptr::null_mut();
        stream.ReadFileFragment(&mut frag_start, 0, size, &mut frag_ctx)?;
        // `None` owner instructs DirectWrite to copy the unpacked SFNT bytes internally.
        let font_file = loader.CreateInMemoryFontFileReference(
            dwrite,
            frag_start as *const c_void,
            size as u32,
            None,
        );
        stream.ReleaseFileFragment(frag_ctx);
        builder.AddFontFile(&font_file?)?;
    }
    let font_set = builder.CreateFontSet()?;
    dwrite.CreateFontCollectionFromFontSet(&font_set)
}

unsafe fn build_subset_fallback(
    dwrite: &IDWriteFactory5,
    viet_collection: &IDWriteFontCollection1,
    latin_ext_collection: &IDWriteFontCollection1,
    family: PCWSTR,
) -> Result<IDWriteFontFallback> {
    let builder = dwrite.CreateFontFallbackBuilder()?;
    // Cover all non-ASCII Unicode planes with bundled Vietnamese first, then Latin-Ext, before
    // falling through to the Windows system fallback (for CJK, Cyrillic, Greek, emoji, etc.).
    let full_non_ascii = [DWRITE_UNICODE_RANGE {
        first: 0x0080,
        last: 0x10_FFFF,
    }];
    let targets = [family.as_ptr()];
    builder.AddMapping(
        &full_non_ascii,
        &targets,
        viet_collection,
        PCWSTR::null(),
        PCWSTR::null(),
        1.0,
    )?;
    builder.AddMapping(
        &full_non_ascii,
        &targets,
        latin_ext_collection,
        PCWSTR::null(),
        PCWSTR::null(),
        1.0,
    )?;
    let sys_fallback = dwrite.GetSystemFontFallback()?;
    builder.AddMappings(&sys_fallback)?;
    builder.CreateFontFallback()
}

pub(crate) unsafe fn read_localized_string(strings: &IDWriteLocalizedStrings) -> String {
    if strings.GetCount() == 0 {
        return String::new();
    }
    let mut idx = 0u32;
    let mut exists = BOOL(0);
    let _ = strings.FindLocaleName(w!("en-US"), &mut idx, &mut exists);
    if !exists.as_bool() {
        idx = 0;
    }
    let len = strings.GetStringLength(idx).unwrap_or(0) as usize;
    let mut buf = vec![0u16; len + 1];
    if strings.GetString(idx, &mut buf).is_ok() {
        String::from_utf16_lossy(&buf[..len])
    } else {
        String::new()
    }
}

/// Resolved glyph-run metadata reported by DirectWrite during layout draw.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRun {
    pub text: String,
    pub family: String,
    pub weight: u32,
    pub simulations: u32,
}

/// Inspects the exact font family, weight, and simulations DirectWrite resolves for every glyph
/// run in `layout` by driving `IDWriteTextLayout::Draw` with a minimal COM `IDWriteTextRenderer`.
#[cfg(test)]
pub fn inspect_resolved_runs(layout: &IDWriteTextLayout) -> Result<Vec<ResolvedRun>> {
    use std::sync::atomic::{AtomicU32, Ordering};
    use windows::core::{IUnknown_Vtbl, GUID, HRESULT};
    use windows::Win32::Foundation::{E_NOINTERFACE, S_OK};
    use windows::Win32::Graphics::DirectWrite::{
        IDWriteFontFace3, IDWritePixelSnapping, IDWritePixelSnapping_Vtbl, IDWriteTextRenderer,
        IDWriteTextRenderer_Vtbl, DWRITE_GLYPH_RUN, DWRITE_GLYPH_RUN_DESCRIPTION, DWRITE_MATRIX,
        DWRITE_MEASURING_MODE, DWRITE_STRIKETHROUGH, DWRITE_UNDERLINE,
    };

    #[repr(C)]
    struct Inspector {
        vtable: *const IDWriteTextRenderer_Vtbl,
        ref_count: AtomicU32,
        runs: Vec<ResolvedRun>,
    }

    impl Inspector {
        const VTABLE: IDWriteTextRenderer_Vtbl = IDWriteTextRenderer_Vtbl {
            base__: IDWritePixelSnapping_Vtbl {
                base__: IUnknown_Vtbl {
                    QueryInterface: Self::query_interface,
                    AddRef: Self::add_ref,
                    Release: Self::release,
                },
                IsPixelSnappingDisabled: Self::is_pixel_snapping_disabled,
                GetCurrentTransform: Self::get_current_transform,
                GetPixelsPerDip: Self::get_pixels_per_dip,
            },
            DrawGlyphRun: Self::draw_glyph_run,
            DrawUnderline: Self::draw_underline,
            DrawStrikethrough: Self::draw_strikethrough,
            DrawInlineObject: Self::draw_inline_object,
        };

        unsafe extern "system" fn query_interface(
            this: *mut c_void,
            iid: *const GUID,
            out: *mut *mut c_void,
        ) -> HRESULT {
            let iid = *iid;
            if iid == windows::core::IUnknown::IID
                || iid == IDWritePixelSnapping::IID
                || iid == IDWriteTextRenderer::IID
            {
                *out = this;
                Self::add_ref(this);
                S_OK
            } else {
                *out = ptr::null_mut();
                E_NOINTERFACE
            }
        }

        unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
            let me = &*(this as *const Self);
            me.ref_count.fetch_add(1, Ordering::Relaxed) + 1
        }

        unsafe extern "system" fn release(this: *mut c_void) -> u32 {
            let me = &*(this as *const Self);
            me.ref_count.fetch_sub(1, Ordering::Release).saturating_sub(1)
        }

        unsafe extern "system" fn is_pixel_snapping_disabled(
            _this: *mut c_void,
            _ctx: *const c_void,
            out: *mut BOOL,
        ) -> HRESULT {
            *out = BOOL(0);
            S_OK
        }

        unsafe extern "system" fn get_current_transform(
            _this: *mut c_void,
            _ctx: *const c_void,
            out: *mut DWRITE_MATRIX,
        ) -> HRESULT {
            *out = DWRITE_MATRIX {
                m11: 1.0,
                m12: 0.0,
                m21: 0.0,
                m22: 1.0,
                dx: 0.0,
                dy: 0.0,
            };
            S_OK
        }

        unsafe extern "system" fn get_pixels_per_dip(
            _this: *mut c_void,
            _ctx: *const c_void,
            out: *mut f32,
        ) -> HRESULT {
            *out = 1.0;
            S_OK
        }

        unsafe extern "system" fn draw_glyph_run(
            this: *mut c_void,
            _ctx: *const c_void,
            _x: f32,
            _y: f32,
            _mode: DWRITE_MEASURING_MODE,
            glyph_run: *const DWRITE_GLYPH_RUN,
            desc: *const DWRITE_GLYPH_RUN_DESCRIPTION,
            _effect: *mut c_void,
        ) -> HRESULT {
            let me = &mut *(this as *mut Self);
            let run = &*glyph_run;
            let desc = &*desc;
            let slice = std::slice::from_raw_parts(desc.string.0, desc.stringLength as usize);
            let text = String::from_utf16_lossy(slice);
            let (family, weight, simulations) = if let Some(face) = run.fontFace.as_ref() {
                if let Ok(face3) = face.cast::<IDWriteFontFace3>() {
                    let fam = face3
                        .GetFamilyNames()
                        .map(|s| read_localized_string(&s))
                        .unwrap_or_default();
                    (
                        fam,
                        face3.GetWeight().0 as u32,
                        face3.GetSimulations().0 as u32,
                    )
                } else {
                    (String::new(), 0, 0)
                }
            } else {
                (String::new(), 0, 0)
            };
            me.runs.push(ResolvedRun {
                text,
                family,
                weight,
                simulations,
            });
            S_OK
        }

        unsafe extern "system" fn draw_underline(
            _this: *mut c_void,
            _ctx: *const c_void,
            _x: f32,
            _y: f32,
            _underline: *const DWRITE_UNDERLINE,
            _effect: *mut c_void,
        ) -> HRESULT {
            S_OK
        }

        unsafe extern "system" fn draw_strikethrough(
            _this: *mut c_void,
            _ctx: *const c_void,
            _x: f32,
            _y: f32,
            _strikethrough: *const DWRITE_STRIKETHROUGH,
            _effect: *mut c_void,
        ) -> HRESULT {
            S_OK
        }

        unsafe extern "system" fn draw_inline_object(
            _this: *mut c_void,
            _ctx: *const c_void,
            _x: f32,
            _y: f32,
            _inline_object: *mut c_void,
            _is_sideways: BOOL,
            _is_right_to_left: BOOL,
            _effect: *mut c_void,
        ) -> HRESULT {
            S_OK
        }
    }

    unsafe {
        let mut inspector = Box::new(Inspector {
            vtable: &Inspector::VTABLE,
            ref_count: AtomicU32::new(1),
            runs: Vec::new(),
        });
        let raw = (&mut *inspector as *mut Inspector).cast::<c_void>();
        let renderer = std::mem::ManuallyDrop::new(IDWriteTextRenderer::from_raw(raw));
        layout.Draw(None, &*renderer, 0.0, 0.0)?;
        Ok(inspector.runs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::tokens::FontWeight;
    use windows::Win32::Graphics::DirectWrite::{DWriteCreateFactory, DWRITE_FACTORY_TYPE_SHARED};

    fn make_bank() -> FontBank {
        let dwrite: IDWriteFactory5 =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).unwrap() };
        FontBank::new(dwrite).unwrap()
    }

    #[test]
    fn inter_all_weights_resolve_latin_latin_ext_and_vietnamese_without_segoe() {
        let bank = make_bank();
        // Mix ASCII, Latin-1 (é, —, °), Latin-Ext (Ł, ó, ź, Č, ě, ş, ğ, ű), and Vietnamese (ế, ệ, ở, ồ, ủ, ₫).
        let sample = "12:34 café — Łódź Český İstanbul Tiếng Việt Phở Hà Nội ₫";

        for weight in [
            FontWeight::Regular,
            FontWeight::Medium,
            FontWeight::SemiBold,
            FontWeight::Bold,
        ] {
            let style = TypeStyle::inter(weight, 15.0, 1.2);
            let layout = bank
                .create_layout(sample, style, TextOptions::default(), 2000.0, 60.0)
                .unwrap();
            let runs = inspect_resolved_runs(&layout).unwrap();
            assert!(!runs.is_empty(), "weight {weight:?} produced no runs");
            for run in &runs {
                assert_eq!(
                    run.family, "Inter",
                    "weight {weight:?} run {:?} fell back to {:?} instead of Inter",
                    run.text, run.family
                );
                assert_eq!(
                    run.weight,
                    weight.as_u32(),
                    "weight {weight:?} run {:?} resolved weight {}",
                    run.text,
                    run.weight
                );
                assert_eq!(
                    run.simulations, 0,
                    "weight {weight:?} run {:?} unexpectedly used synthetic simulation {}",
                    run.text, run.simulations
                );
            }
        }
    }

    #[test]
    fn jetbrains_mono_resolves_latin_latin_ext_and_vietnamese_without_segoe() {
        let bank = make_bank();
        let sample = "42% · 12.4 / 32 GB · Łódź · Tiếng Việt ₫";
        let style = TypeStyle::mono(11.5, 1.2);
        let layout = bank
            .create_layout(sample, style, TextOptions::default(), 2000.0, 60.0)
            .unwrap();
        let runs = inspect_resolved_runs(&layout).unwrap();
        assert!(!runs.is_empty());
        for run in &runs {
            assert_eq!(
                run.family, "JetBrains Mono",
                "mono run {:?} fell back to {:?} instead of JetBrains Mono",
                run.text, run.family
            );
            assert_eq!(run.weight, 400);
            assert_eq!(run.simulations, 0);
        }
    }

    #[test]
    fn non_latin_scripts_and_emoji_fall_back_to_system_fonts_while_vietnamese_stays_inter() {
        let bank = make_bank();
        let sample = "Tiếng Việt 日本語 🎵";
        let style = TypeStyle::inter(FontWeight::SemiBold, 14.0, 1.2);
        let layout = bank
            .create_layout(sample, style, TextOptions::default(), 2000.0, 60.0)
            .unwrap();
        let runs = inspect_resolved_runs(&layout).unwrap();

        let viet_runs: Vec<_> = runs
            .iter()
            .filter(|r| r.text.contains("Ti") || r.text.contains('ế') || r.text.contains('ệ'))
            .collect();
        assert!(!viet_runs.is_empty());
        for r in viet_runs {
            assert_eq!(r.family, "Inter", "Vietnamese run {:?} must stay Inter", r.text);
        }

        let cjk_runs: Vec<_> = runs.iter().filter(|r| r.text.contains('日')).collect();
        assert!(!cjk_runs.is_empty());
        for r in cjk_runs {
            assert_ne!(r.family, "Inter", "CJK should fall back to a system font");
            assert!(!r.family.is_empty());
        }

        let emoji_runs: Vec<_> = runs.iter().filter(|r| r.text.contains('🎵')).collect();
        assert!(!emoji_runs.is_empty());
        for r in emoji_runs {
            assert_ne!(r.family, "Inter", "Emoji should fall back to a system font");
            assert!(!r.family.is_empty());
        }
    }

    #[test]
    fn tabular_digits_produce_equal_advance_width_for_narrow_and_wide_digits() {
        let bank = make_bank();
        let style = TypeStyle::inter_tabular(FontWeight::SemiBold, 72.0, 1.0);
        let (w1, _) = bank
            .measure("11:11", style, TextOptions::default(), 600.0, 100.0)
            .unwrap();
        let (w8, _) = bank
            .measure("88:88", style, TextOptions::default(), 600.0, 100.0)
            .unwrap();
        assert!(
            (w1 - w8).abs() < 0.5,
            "tabular figures should match width: 11:11={w1}, 88:88={w8}"
        );
    }
}
