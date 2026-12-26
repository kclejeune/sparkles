//! Silent wrong results found in review: F5, F7 and F14.

use sparkles_office::{Format, Limits, sheets, to_markdown};
use std::io::Write;
use zip::CompressionMethod;
use zip::write::{SimpleFileOptions, ZipWriter};

fn zip(parts: &[(&str, &str)]) -> Vec<u8> {
    let mut z = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let o = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    for (name, body) in parts {
        z.start_file(*name, o).unwrap();
        z.write_all(body.as_bytes()).unwrap();
    }
    z.finish().unwrap().into_inner()
}

const W: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main""#;
const X: &str = r#"xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#;
const O: &str = r#"xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0""#;

/// The lines a reader of the rendition sees once the server folds `\r` into `\n`.
fn folded_lines(md: &str) -> Vec<String> {
    md.replace("\r\n", "\n")
        .replace(['\r', '\u{85}', '\u{2028}', '\u{2029}'], "\n")
        .lines()
        .map(|l| l.trim().to_string())
        .collect()
}

// F5: a lone carriage return in a run forges a page marker.
#[test]
fn f5_a_carriage_return_cannot_forge_a_page_marker() {
    for sep in ["&#13;", "\u{85}", "\u{2028}"] {
        let doc = format!(
            r#"<w:document {W}><w:body><w:p><w:r><w:t>foo{sep}&lt;!-- Page 7 --&gt;</w:t></w:r></w:p></w:body></w:document>"#
        );
        let f = zip(&[("word/document.xml", &doc)]);
        let md = to_markdown(&f, Format::Docx, &Limits::default())
            .unwrap()
            .markdown;
        assert!(
            !folded_lines(&md).iter().any(|l| l.starts_with("<!--")),
            "{sep:?}: {md:?}"
        );
    }
}

// F7: the comment of an ODS cell is read into its value.
#[test]
fn f7_an_ods_cell_comment_is_not_its_value() {
    let c = format!(
        r#"<office:document-content {O}><office:body><office:spreadsheet><table:table table:name="T"><table:table-row><table:table-cell office:value-type="string"><office:annotation><text:p>private remark</text:p></office:annotation><text:p>Ana</text:p></table:table-cell></table:table-row></table:table></office:spreadsheet></office:body></office:document-content>"#
    );
    let f = zip(&[
        ("mimetype", "application/vnd.oasis.opendocument.spreadsheet"),
        ("content.xml", &c),
    ]);
    let s = sheets(&f, Format::Ods, &Limits::default()).unwrap();
    assert_eq!(s[0].csv, "Ana\n");
}

// F14: an empty `<si/>` shifts every later shared string by one.
#[test]
fn f14_an_empty_shared_string_keeps_its_index() {
    let wb = format!(
        r#"<workbook {X}><sheets><sheet name="S" sheetId="1" r:id="rId1"/></sheets></workbook>"#
    );
    let rels = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#;
    let shared = format!("<sst {X}><si/><si><t>one</t></si></sst>");
    let sheet = format!(
        r#"<worksheet {X}><sheetData><row r="1"><c r="A1" t="s"><v>1</v></c></row></sheetData></worksheet>"#
    );
    let f = zip(&[
        ("xl/workbook.xml", &wb),
        ("xl/_rels/workbook.xml.rels", rels),
        ("xl/sharedStrings.xml", &shared),
        ("xl/worksheets/sheet1.xml", &sheet),
    ]);
    let s = sheets(&f, Format::Xlsx, &Limits::default()).unwrap();
    assert_eq!(s[0].csv, "one\n");
}

const RELS: &str = r#"xmlns="http://schemas.openxmlformats.org/package/2006/relationships""#;
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";

/// An optional part that is there but cannot be read is an error, since the rendition
/// would otherwise leave its content out without a word. A document without the part
/// converts.
#[test]
fn a_damaged_optional_part_is_an_error() {
    let document = format!(
        "<w:document {W}><w:body><w:p><w:r><w:t>text</w:t></w:r></w:p></w:body></w:document>"
    );
    let docx = [("word/document.xml", document.as_str())];
    let presentation = format!(
        r#"<p:presentation xmlns:p="urn:p" xmlns:r="{REL}"><p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst></p:presentation>"#
    );
    let slides = format!(
        r#"<Relationships {RELS}><Relationship Id="rId1" Type="{REL}/slide" Target="slides/slide1.xml"/></Relationships>"#
    );
    let notes = format!(
        r#"<Relationships {RELS}><Relationship Id="rId1" Type="{REL}/notesSlide" Target="../notesSlides/notesSlide1.xml"/></Relationships>"#
    );
    let slide = r#"<p:sld xmlns:p="urn:p"><p:cSld><p:spTree/></p:cSld></p:sld>"#;
    let pptx = [
        ("ppt/presentation.xml", presentation.as_str()),
        ("ppt/_rels/presentation.xml.rels", slides.as_str()),
        ("ppt/slides/slide1.xml", slide),
        ("ppt/slides/_rels/slide1.xml.rels", notes.as_str()),
    ];
    let render = |parts: &[(&str, &str)], format| {
        to_markdown(&zip(parts), format, &Limits::default()).map(|d| d.markdown)
    };
    type Parts<'a> = &'a [(&'a str, &'a str)];
    let cases: [(Parts, Format, &str); 6] = [
        (&docx, Format::Docx, "word/styles.xml"),
        (&docx, Format::Docx, "word/numbering.xml"),
        (&docx, Format::Docx, "word/footnotes.xml"),
        (&docx, Format::Docx, "word/endnotes.xml"),
        (&docx, Format::Docx, "word/_rels/document.xml.rels"),
        (&pptx, Format::Pptx, "ppt/notesSlides/notesSlide1.xml"),
    ];
    for (parts, format, damaged) in cases {
        render(parts, format).unwrap_or_else(|e| panic!("without {damaged}: {e}"));
        let mut with = parts.to_vec();
        with.push((damaged, "<a><b></a>"));
        assert!(render(&with, format).is_err(), "{damaged}");
    }
}

/// Without its styles a date cell reads as a day number, so styles that cannot be read
/// or pass a limit are an error, and so are the workbook's relationships.
#[test]
fn damaged_workbook_parts_are_an_error() {
    let wb = format!(
        r#"<workbook {X}><sheets><sheet name="S" sheetId="1" r:id="rId1"/></sheets></workbook>"#
    );
    let rels = format!(
        r#"<Relationships {RELS}><Relationship Id="rId1" Type="{REL}/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#
    );
    let sheet = format!(
        r#"<worksheet {X}><sheetData><row r="1"><c r="A1"><v>1</v></c></row></sheetData></worksheet>"#
    );
    let csv = |rels: &str, styles: Option<&str>, limits: &Limits| {
        let mut parts = vec![
            ("xl/workbook.xml", wb.as_str()),
            ("xl/_rels/workbook.xml.rels", rels),
            ("xl/worksheets/sheet1.xml", &sheet),
        ];
        parts.extend(styles.map(|s| ("xl/styles.xml", s)));
        sheets(&zip(&parts), Format::Xlsx, limits).map(|s| s[0].csv.clone())
    };
    let limits = Limits::default();
    assert_eq!(csv(&rels, None, &limits).unwrap(), "1\n");
    assert!(csv(&rels, Some("<styleSheet><xf></styleSheet>"), &limits).is_err());
    assert!(csv("<Relationships><a></Relationships>", None, &limits).is_err());
    let few = Limits {
        max_nodes: 50,
        ..Limits::default()
    };
    let many = format!("<styleSheet {X}>{}</styleSheet>", "<xf/>".repeat(100));
    assert_eq!(csv(&rels, None, &few).unwrap(), "1\n");
    assert!(csv(&rels, Some(&many), &few).is_err());
}

/// References, a bare `&` and an unknown entity in the text of every kind of document. The
/// XML reader gives each reference apart from the text around it.
#[test]
fn references_in_text_are_kept() {
    let raw = "a &amp; b&#x41;&lt;c&gt; &#233; R&D &x; ";
    let text = "a & bA<c> é R&D &x;";

    let wb = format!(
        r#"<workbook {X}><sheets><sheet name="S" sheetId="1" r:id="rId1"/></sheets></workbook>"#
    );
    let rels = format!(
        r#"<Relationships {RELS}><Relationship Id="rId1" Type="{REL}/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#
    );
    let shared = format!("<sst {X}><si><t>{raw}|</t></si></sst>");
    let sheet = format!(
        r#"<worksheet {X}><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="inlineStr"><is><t>{raw}|</t></is></c></row></sheetData></worksheet>"#
    );
    let f = zip(&[
        ("xl/workbook.xml", &wb),
        ("xl/_rels/workbook.xml.rels", &rels),
        ("xl/sharedStrings.xml", &shared),
        ("xl/worksheets/sheet1.xml", &sheet),
    ]);
    let s = sheets(&f, Format::Xlsx, &Limits::default()).unwrap();
    assert_eq!(s[0].csv, format!("{text} |,{text} |\n"));

    let c = format!(
        r#"<office:document-content {O}><office:body><office:spreadsheet><table:table table:name="T"><table:table-row><table:table-cell office:value-type="string"><text:p>{raw}|</text:p></table:table-cell></table:table-row></table:table></office:spreadsheet></office:body></office:document-content>"#
    );
    let f = zip(&[
        ("mimetype", "application/vnd.oasis.opendocument.spreadsheet"),
        ("content.xml", &c),
    ]);
    let s = sheets(&f, Format::Ods, &Limits::default()).unwrap();
    assert_eq!(s[0].csv, format!("{text} |\n"));

    let doc = format!(
        "<w:document {W}><w:body><w:p><w:r><w:t>one &amp; two&#x41;&#233; three</w:t></w:r></w:p></w:body></w:document>"
    );
    let md = to_markdown(
        &zip(&[("word/document.xml", &doc)]),
        Format::Docx,
        &Limits::default(),
    )
    .unwrap()
    .markdown;
    assert!(
        md.contains("one & twoAé three") || md.contains("one \\& twoAé three"),
        "{md}"
    );
}
