use crate::{
    abi::*,
    assets::{field, tokens, with_file},
};
use std::str::FromStr;

struct Parser(std::vec::IntoIter<String>);
impl Parser {
    fn next(&mut self) -> Option<String> {
        self.0.next()
    }
    fn expect(&mut self, s: &str) -> Option<()> {
        self.next()?.eq_ignore_ascii_case(s).then_some(())
    }
    fn num<T: FromStr>(&mut self) -> Option<T> {
        self.next()?.parse().ok()
    }
}
pub struct Font {
    pub header: Box<fontheader_t>,
    // Client code reads these through the ABI header, so keep their addresses stable.
    pages: Vec<Box<fontheader_sgl_t>>,
    table: Vec<fontchartable_t>,
}
fn load(ri: &RefImport, name: &str) -> Option<Parser> {
    Some(Parser(
        with_file(ri, &format!("fonts/{name}.RitualFont"), tokens)?.into_iter(),
    ))
}
fn page(
    name: &str,
    mut p: Parser,
    texture: &mut impl FnMut(&str) -> i32,
) -> Option<Box<fontheader_sgl_t>> {
    let mut pg: Box<fontheader_sgl_t> = Box::new(unsafe { std::mem::zeroed() });
    pg.indirection.fill(-1);
    field(&mut pg.name, name);
    while let Some(key) = p.next() {
        match key.to_ascii_lowercase().as_str() {
            "height" => pg.height = p.num()?,
            "aspect" => pg.aspectRatio = p.num()?,
            "indirections" => {
                p.expect("{")?;
                for i in &mut pg.indirection {
                    *i = p.num()?;
                    // The client also indexes the page directly through this C array.
                    if !(-1..=255).contains(i) {
                        return None;
                    }
                }
                p.expect("}")?;
            }
            "locations" => {
                p.expect("{")?;
                for loc in &mut pg.locations {
                    p.expect("{")?;
                    let mut xy = || {
                        Some([
                            p.num::<f32>()? / 256.,
                            p.num::<f32>()? * pg.aspectRatio / 256.,
                        ])
                    };
                    loc.pos = xy()?;
                    loc.size = xy()?;
                    p.expect("}")?;
                }
                p.expect("}")?;
            }
            _ => return None,
        }
    }
    if !(pg.height.is_finite()
        && pg.aspectRatio.is_finite()
        && pg.height > 0.
        && pg.height <= 4096.
        && pg.aspectRatio > 0.
        && pg.aspectRatio <= 64.
        && pg.locations.iter().all(|l| {
            l.pos[0].is_finite()
                && l.pos[1].is_finite()
                && l.size[0].is_finite()
                && l.size[1].is_finite()
        }))
    {
        return None;
    }
    pg.trhandle = texture(&format!("gfx/fonts/{name}"));
    (pg.trhandle > 0).then_some(pg)
}
impl Font {
    pub fn new(ri: &RefImport, name: &str, mut texture: impl FnMut(&str) -> i32) -> Option<Self> {
        let mut p = load(ri, name)?;
        let mut header: Box<fontheader_t> = Box::new(unsafe { std::mem::zeroed() });
        field(&mut header.name, name);
        let mut pages = Vec::new();
        let mut table = Vec::new();
        match p.next()?.to_ascii_lowercase().as_str() {
            "ritfont" => pages.push(page(name, p, &mut texture)?),
            "ritfontlist" => {
                while let Some(key) = p.next() {
                    match key.to_ascii_lowercase().as_str() {
                        "codepage" => header.codePage = p.num()?,
                        "chars" => header.charTableLength = p.num()?,
                        "pages" => header.numPages = p.num()?,
                        "ritfontname" => {
                            p.expect("{")?;
                            if !(1..=32).contains(&header.numPages) {
                                return None;
                            }
                            for _ in 0..header.numPages {
                                let name = p.next()?;
                                let mut pg = load(ri, &name)?;
                                pg.expect("ritfont")?;
                                pages.push(page(&name, pg, &mut texture)?);
                            }
                            p.expect("}")?;
                        }
                        "chartable" => {
                            p.expect("{")?;
                            if !(1..=65536).contains(&header.charTableLength) {
                                return None;
                            }
                            for _ in 0..header.charTableLength {
                                p.expect("{")?;
                                table.push(fontchartable_t {
                                    cp: p.num()?,
                                    index: p.num()?,
                                    loc: p.num()?,
                                });
                                p.next()?;
                                p.expect("}")?;
                            }
                            p.expect("}")?;
                        }
                        _ => return None,
                    }
                }
                if pages.is_empty()
                    || pages.len() != header.numPages as usize
                    || table.is_empty()
                    || table.len() != header.charTableLength as usize
                    || table.iter().any(|c| c.index as usize >= pages.len())
                {
                    return None;
                }
                table.sort_by_key(|c| c.cp);
                header.charTable = table.as_mut_ptr();
            }
            _ => return None,
        }
        for (dst, pg) in header.sgl.iter_mut().zip(&mut pages) {
            *dst = &mut **pg
        }
        Some(Self {
            header,
            pages,
            table,
        })
    }
    #[inline]
    pub fn height(&self) -> f32 {
        self.pages[0].height
    }
    #[inline]
    pub fn layout(&self, text: &[u8], mut glyph: impl FnMut([f32; 4], [f32; 4], i32)) -> f32 {
        let (mut x, mut y, mut widest) = (0f32, 0f32, 0f32);
        let line_height = self.pages[0].height;
        let single_page = self.header.numPages == 0;
        let mut chars = text.iter().copied();
        while let Some(c) = chars.next() {
            match c {
                b'\n' => {
                    widest = widest.max(x);
                    x = 0.;
                    y += line_height;
                    continue;
                }
                b'\r' => {
                    x = 0.;
                    continue;
                }
                _ => {}
            }
            let ch = if c == b'\t' { b' ' } else { c };
            let (pg, idx) = if single_page {
                let pg = &self.pages[0];
                let i = pg.indirection[ch as usize];
                (
                    pg,
                    if i < 0 {
                        pg.indirection[b'?' as usize]
                    } else {
                        i
                    } as usize,
                )
            } else {
                let lead = match self.header.codePage {
                    932 => (0x81..=0x9f).contains(&ch) || (0xe0..=0xfc).contains(&ch),
                    936 | 949 | 950 => (0x81..=0xfe).contains(&ch),
                    _ => false,
                };
                let cp = if lead {
                    let Some(lo) = chars.next() else { break };
                    u16::from_be_bytes([ch, lo])
                } else {
                    ch.into()
                };
                let Ok(i) = self.table.binary_search_by_key(&cp, |c| c.cp) else {
                    continue;
                };
                let cell = self.table[i];
                (&self.pages[cell.index as usize], cell.loc as usize)
            };
            let Some(loc) = pg.locations.get(idx) else {
                continue;
            };
            let width = loc.size[0] * 256.;
            if c == b'\t' {
                x += 3. * width;
                continue;
            }
            glyph(
                [x, y, width, pg.height],
                [
                    loc.pos[0],
                    loc.pos[1],
                    loc.pos[0] + loc.size[0],
                    loc.pos[1] + loc.size[1],
                ],
                pg.trhandle,
            );
            x += width;
        }
        widest.max(x)
    }
}
