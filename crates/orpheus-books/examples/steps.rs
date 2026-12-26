//! One step of the Books desk after the other, for `cargo xtask per-step`
//! (xtask/src/perstep.rs): each lies between two calls of
//! [`orpheus_step_mark`], and a line on stdout says what kind it was.
//!
//! `steps IMAGE JOB`: IMAGE is a freshly formatted card, JOB `search`,
//! `text`, `markdown`, `fb2` or `epub`.

use orpheus_books::inflate::SCRATCH;
use orpheus_books::layout::{self, Metrics, Params};
use orpheus_books::shelf::{Desk, KIND_NAMES, Req, Scope, Shelf, StepMem};
use orpheus_fs::host::{FileDisk, block_on};
use orpheus_fs::{CacheSlot, MountOptions, OpenMode, Volume};

#[path = "../tests/common/epubkit.rs"]
mod kit;

/// Between two steps.
#[inline(never)]
#[unsafe(no_mangle)]
pub extern "C" fn orpheus_step_mark(n: u32) {
    std::hint::black_box(n);
}

struct Mono;
impl Metrics for Mono {
    fn advance(&self, c: char, _: u8) -> u16 {
        if layout::breaks_around(c) { 12 } else { 6 }
    }
}

const P: Params =
    Params { width: 110, height: 100, line: 16, gap: 3, indent: 8, inset: 8, justify: false, font: 0 };

/// An EPUB of one chapter.
fn epub(chapter: &str) -> Vec<u8> {
    use kit::Part;
    let container = br#"<?xml version="1.0"?><container xmlns="urn:oasis:names:tc:opendocument:xmlns:container" version="1.0"><rootfiles><rootfile full-path="OEBPS/book.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#;
    let opf = br#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>One Part</dc:title><dc:creator>Nobody</dc:creator><dc:language>en</dc:language></metadata><manifest><item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/><item id="c0" href="c0.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c0"/></spine></package>"#;
    let nav = br#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body><nav epub:type="toc"><ol><li><a href="c0.xhtml#s">One</a></li></ol></nav></body></html>"#;
    kit::zip(
        &[
            Part::new("mimetype", b"application/epub+zip", false),
            Part::new("META-INF/container.xml", container, true),
            Part::new("OEBPS/book.opf", opf, true),
            Part::new("OEBPS/nav.xhtml", nav, true),
            Part::new("OEBPS/c0.xhtml", chapter.as_bytes(), true),
        ],
        b"",
    )
}

fn main() {
    let mut args = std::env::args().skip(1);
    let (Some(img), Some(job)) = (args.next(), args.next()) else { panic!("steps IMAGE JOB") };
    let mut cache = vec![CacheSlot::EMPTY; 8];
    let dev = FileDisk::open(std::path::Path::new(&img)).unwrap();
    let mut vol = block_on(Volume::mount(dev, &mut cache, MountOptions::default())).unwrap();
    for d in ["/Books"].iter().chain(orpheus_books::files::DIRS.iter()) {
        let _ = block_on(vol.create_dir(d));
    }
    let mut put = |path: &str, data: &[u8]| {
        let mut f = block_on(vol.open(path, OpenMode::Truncate)).unwrap();
        block_on(vol.write(&mut f, data)).unwrap();
        block_on(vol.close(f)).unwrap();
    };
    let words = |i: usize| kit::sentence(i, 40);
    let mut text = String::from("Title: A Book\r\nAuthor: Nobody\r\n\r\nCHAPTER I.\r\n\r\n");
    (0..200).for_each(|i| text.push_str(&format!("{}\r\n\r\n", words(i))));
    put("/Books/a1.txt", text.as_bytes());
    let mut x = String::from("<html><body><h1 id=\"s\">One</h1>");
    (0..200).for_each(|i| x.push_str(&format!("<p>{}</p>", words(i))));
    x.push_str("</body></html>");
    put("/Books/a2.epub", &epub(&x));
    let mut md = String::from("# Marks\n\n");
    (0..200).for_each(|i| match i % 5 {
        0 => md.push_str(&format!("## {}\n\n", kit::sentence(i, 5))),
        1 => md.push_str(&format!(
            "* {}\n* **{}** and `{}`\n\n",
            words(i),
            kit::sentence(i, 3),
            kit::sentence(i, 2)
        )),
        _ => md.push_str(&format!(
            "{} *{}* [{}](a.html)\n\n",
            words(i),
            kit::sentence(i, 4),
            kit::sentence(i, 2)
        )),
    });
    put("/Books/a3.md", md.as_bytes());
    let mut fb = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><FictionBook xmlns=\"http://www.gribuser.ru/xml/fictionbook/2.0\"><description><title-info><author><first-name>No</first-name><last-name>Body</last-name></author><book-title>Fiction</book-title><lang>en</lang></title-info></description><body>",
    );
    (0..200).for_each(|i| {
        if i % 20 == 0 {
            fb.push_str(&format!(
                "{}<section><title><p>{}</p></title>",
                if i > 0 { "</section>" } else { "" },
                kit::sentence(i, 4)
            ));
        }
        fb.push_str(&format!("<p>{} <emphasis>{}</emphasis>.</p>", words(i), kit::sentence(i, 3)));
    });
    fb.push_str("</section></body></FictionBook>");
    put("/Books/a4.fb2", fb.as_bytes());
    for i in 0..6 {
        put(&format!("/Books/z{i}.txt"), b"Title: Small\r\n\r\nx\r\n");
    }
    block_on(vol.flush()).unwrap();
    vol.set_write_prefix(Some("/.orpheus"));

    let (mut sh, mut desk, mut mem) = (Shelf::new(), Desk::new(), StepMem::new());
    let mut scratch = vec![0u8; SCRATCH];
    let mut n = 0u32;
    let mut idle = |sh: &mut Shelf, vol: &mut Volume<'_, FileDisk>, say: bool, lent: bool| {
        desk.mkdir = true;
        loop {
            let kind = desk.next_kind(sh).map_or("none", |k| KIND_NAMES[k as usize]);
            if say {
                println!("{n} {kind}");
                orpheus_step_mark(n);
                n += 1;
            }
            let s = if lent { Some(&mut scratch[..]) } else { None };
            let more = block_on(desk.step_with(sh, vol, &mut mem, &Mono, s));
            if say {
                orpheus_step_mark(u32::MAX);
            }
            if !more {
                return;
            }
        }
    };
    sh.request(Req::Params(P));
    sh.request(Req::Library(Scope::BooksFolder));
    idle(&mut sh, &mut vol, job == "search", false);
    let title = match job.as_str() {
        "search" => return,
        "text" => "A Book",
        "markdown" => "Marks",
        "fb2" => "Fiction",
        _ => "a2",
    };
    let row = (0..sh.lib.count).find(|&i| sh.lib.row(i).is_some_and(|b| b.title.as_str() == title));
    sh.request(Req::Open(row.expect("the book is listed")));
    idle(&mut sh, &mut vol, true, job == "epub");
}
