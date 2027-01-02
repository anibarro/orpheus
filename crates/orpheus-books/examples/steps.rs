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

/// A piece of a chapter: a plain paragraph, or one with a tag at every word
/// (the player: a book like that loaded 76 lines in 250 faults for
/// `xhtml::element` alone, 2026-12-26), a list, a table, a verse.
fn markup(i: usize, text: &str) -> String {
    let each = |(k, w): (usize, &str)| match k % 8 {
        0 => format!("<em>{w}</em> "),
        1 => format!("<strong class=\"x\">{w}</strong> "),
        2 => format!("<a href=\"#p{k}\" id=\"w{i}-{k}\">{w}</a> "),
        3 => format!("<span>{w}</span>&#8212;"),
        4 => format!("<b><i>{w}</i></b>&nbsp;"),
        5 => format!("<small>{w}</small><br/>"),
        6 => format!("{w} &amp; "),
        _ => format!("{w} "),
    };
    let tagged = || text.split(' ').enumerate().map(each).collect::<String>();
    let list = |t: &str| text.split(' ').map(|w| format!("<{t}>{w}</{t}>\n")).collect::<String>();
    match i % 8 {
        0 => format!("<h2 id=\"p{i}\">{}</h2><hr/>", kit::sentence(i, 5)),
        1 | 2 => format!("<p class=\"t\">{}</p>\n", tagged()),
        3 => format!("<ul>{}</ul><ol start=\"3\">{}</ol>", list("li"), list("li")),
        4 => format!("<table><tr>{}</tr></table><!-- {text} -->", list("td")),
        5 => format!("<blockquote><div>{}</div></blockquote><pre>{text}\n {text}</pre>", tagged()),
        _ => format!("<p>{text}</p>\n"),
    }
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
    (0..200).for_each(|i| {
        text.push_str(&match i % 5 {
            // Hard-wrapped, dialogue, and letters outside ASCII.
            0 => format!("CHAPTER {}\r\n\r\n* * *\r\n\r\n", i + 2),
            1 => words(i).split(' ').map(|w| format!("\u{ab}{w}\u{bb} caf\u{e9}\r\n")).collect(),
            2 => words(i).split(' ').map(|w| format!("    {w}\r\n")).collect(),
            _ => format!("{}\r\n\r\n", words(i)),
        });
    });
    // One byte a letter: Windows-1252.
    let text: Vec<u8> = text.chars().map(|c| u8::try_from(u32::from(c)).unwrap()).collect();
    put("/Books/a1.txt", &text);
    let mut x = String::from("<html><body><h1 id=\"s\">One</h1>");
    (0..200).for_each(|i| x.push_str(&markup(i, &words(i))));
    x.push_str("</body></html>");
    // A file of one's own in its place.
    let own = args.next().map(|f| std::fs::read(f).unwrap());
    put("/Books/a2.epub", &own.unwrap_or_else(|| epub(&x)));
    let mut md = String::from("# Marks\n\n");
    (0..200).for_each(|i| match i % 8 {
        5 => {
            for (k, w) in words(i).split(' ').enumerate() {
                md.push_str(&match k % 5 {
                    0 => format!("*{w}* "),
                    1 => format!("**{w}** "),
                    2 => format!("[{w}](a.html) "),
                    3 => format!("\\*{w}\\_ `x` "),
                    _ => format!("_{w}_ \u{2014} "),
                });
            }
            md.push_str("\n\n---\n\n");
        }
        6 => words(i).split(' ').enumerate().for_each(|(k, w)| {
            md.push_str(&format!("{} {w}\n", if k % 2 == 0 { "3." } else { ">" }));
        }),
        7 => md.push_str(&format!("```\n{}\n```\n\n", words(i).replace(' ', "\n"))),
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
        fb.push_str(&match i % 4 {
            0 => {
                let w = words(i);
                let each = |(k, w): (usize, &str)| match k % 4 {
                    0 => format!("<emphasis>{w}</emphasis> "),
                    1 => format!("<strong>{w}</strong> &amp; "),
                    2 => format!("<a l:href=\"#n{k}\">{w}</a> "),
                    _ => format!("{w} "),
                };
                format!("<p>{}</p>", w.split(' ').enumerate().map(each).collect::<String>())
            }
            1 => format!("<poem><stanza><v>{}</v><v>{}</v></stanza></poem><empty-line/>", words(i), words(i)),
            _ => format!("<p>{} <emphasis>{}</emphasis>.</p>", words(i), kit::sentence(i, 3)),
        });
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
        _ => "",
    };
    let others = ["A Book", "Marks", "Fiction", "Small"];
    let row = (0..sh.lib.count).find(|&i| {
        sh.lib.row(i).is_some_and(|b| {
            let t = b.title.as_str();
            if title.is_empty() { !others.contains(&t) } else { t == title }
        })
    });
    sh.request(Req::Open(row.expect("the book is listed")));
    idle(&mut sh, &mut vol, true, job == "epub");
}
