use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
use lopdf::content::{Content, Operation};
use lopdf::{dictionary, Document, Object, Stream};
use std::io::{Cursor, Write};
use tempfile::TempDir;
use tower::ServiceExt;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

use resume_parser::api::{build_router, AppState};
use resume_parser::extractors::ocr::OcrEngineWrapper;
use resume_parser::schemas::{BlockType, InputFormat, LinkType, RawBlock};
use resume_parser::{parse_bytes, ParseOptions, ResumeParseOutput};

fn collect_blocks_flat<'a>(blocks: &'a [RawBlock], out: &mut Vec<&'a RawBlock>) {
    for b in blocks {
        out.push(b);
        collect_blocks_flat(&b.children, out);
    }
}

fn pdf_str(s: &str) -> Object {
    // Encode UTF-8/WinAnsi cleanly; for non-ASCII like '•' use UTF-16BE BOM so lopdf round-trips verbatim
    if s.is_ascii() {
        Object::string_literal(s)
    } else {
        let mut bytes = vec![0xFE, 0xFF];
        for unit in s.encode_utf16() {
            bytes.extend_from_slice(&unit.to_be_bytes());
        }
        Object::String(bytes, lopdf::StringFormat::Literal)
    }
}

fn build_multicolumn_pdf_bytes() -> Vec<u8> {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();

    let font_regular_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });
    let font_bold_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica-Bold",
    });

    let mut ops: Vec<Operation> = Vec::new();
    let mut add_text = |font: &str, size: f32, x: f32, y: f32, text: &str| {
        ops.push(Operation::new("BT", vec![]));
        ops.push(Operation::new(
            "Tf",
            vec![Object::Name(font.as_bytes().to_vec()), size.into()],
        ));
        ops.push(Operation::new(
            "Tm",
            vec![1.into(), 0.into(), 0.into(), 1.into(), x.into(), y.into()],
        ));
        ops.push(Operation::new("Tj", vec![pdf_str(text)]));
        ops.push(Operation::new("ET", vec![]));
    };

    // Full-width top banner (page height 792pt; y=740 is near top)
    add_text("F2", 20.0, 50.0, 742.0, "Elena Rostova");
    add_text(
        "F1",
        10.0,
        50.0,
        720.0,
        "San Francisco, CA | elena.rostova@example.com | +1 (415) 555-0192 | github.com/erostova | linkedin.com/in/erostova",
    );

    // Left column (x=45..225)
    add_text("F2", 12.5, 45.0, 675.0, "SKILLS");
    add_text("F1", 10.0, 45.0, 655.0, "Languages: Rust, Go, TypeScript, C++");
    add_text("F1", 10.0, 45.0, 638.0, "Systems: Tokio, Axum, gRPC, PostgreSQL");

    add_text("F2", 12.5, 45.0, 600.0, "EDUCATION");
    add_text("F2", 10.5, 45.0, 580.0, "Stanford University");
    add_text(
        "F1",
        10.0,
        45.0,
        564.0,
        "M.S. Computer Science, 2018 - 2020; GPA: 3.92/4.0",
    );

    add_text("F2", 12.5, 45.0, 526.0, "LANGUAGES");
    add_text("F1", 10.0, 45.0, 508.0, "English (Native), Spanish (Fluent)");

    // Right column (x=290..560) — intentionally sharing Y coordinates with left column!
    add_text("F2", 12.5, 290.0, 675.0, "EXPERIENCE");
    add_text(
        "F2",
        10.5,
        290.0,
        655.0,
        "Staff Systems Engineer | HyperScale Labs | Jan 2021 - Present",
    );
    add_text(
        "F1",
        10.0,
        296.0,
        635.0,
        "• Architected low-latency parser in Rust; reduced p99 latency by 42.5%, saving $1.2M/yr.",
    );
    add_text(
        "F1",
        10.0,
        296.0,
        615.0,
        "• Built multi-region ingestion pipeline (Kafka, ClickHouse) handling 250,000 events/sec.",
    );

    let content = Content { operations: ops };
    let content_id = doc.add_object(Stream::new(dictionary! {}, content.encode().unwrap()));

    // Link annotations on top contact bar
    let link1_id = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Link",
        "Rect" => vec![145.into(), 716.into(), 275.into(), 730.into()],
        "A" => dictionary! { "S" => "URI", "URI" => Object::string_literal("mailto:elena.rostova@example.com") },
    });
    let link2_id = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Link",
        "Rect" => vec![380.into(), 716.into(), 465.into(), 730.into()],
        "A" => dictionary! { "S" => "URI", "URI" => Object::string_literal("https://github.com/erostova") },
    });

    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Contents" => content_id,
        "Annots" => vec![link1_id.into(), link2_id.into()],
        "Resources" => dictionary! {
            "Font" => dictionary! {
                "F1" => font_regular_id,
                "F2" => font_bold_id,
            }
        },
    });

    let pages = dictionary! {
        "Type" => "Pages",
        "Kids" => vec![page_id.into()],
        "Count" => 1,
    };
    doc.objects.insert(pages_id, Object::Dictionary(pages));

    let info_id = doc.add_object(dictionary! {
        "Title" => Object::string_literal("Elena Rostova Resume"),
        "Author" => Object::string_literal("Elena Rostova"),
    });

    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    doc.trailer.set("Info", info_id);

    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

fn push_text(ops: &mut Vec<Operation>, font: &str, size: f32, x: f32, y: f32, text: &str) {
    ops.push(Operation::new("BT", vec![]));
    ops.push(Operation::new(
        "Tf",
        vec![Object::Name(font.as_bytes().to_vec()), size.into()],
    ));
    ops.push(Operation::new(
        "Tm",
        vec![1.into(), 0.into(), 0.into(), 1.into(), x.into(), y.into()],
    ));
    ops.push(Operation::new("Tj", vec![pdf_str(text)]));
    ops.push(Operation::new("ET", vec![]));
}

fn build_table_image_links_pdf_bytes() -> Vec<u8> {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();

    let font_regular_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });
    let font_bold_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica-Bold",
    });

    // Embedded 20x20 RGB image XObject
    let mut rgb_raw = Vec::with_capacity(20 * 20 * 3);
    for y in 0..20 {
        for x in 0..20 {
            rgb_raw.push((x * 12) as u8);
            rgb_raw.push((y * 12) as u8);
            rgb_raw.push(200);
        }
    }
    let img_xobj_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 20,
            "Height" => 20,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
        },
        rgb_raw,
    ));

    let mut ops: Vec<Operation> = Vec::new();
    push_text(&mut ops, "F2", 18.0, 50.0, 740.0, "Jordan Vance");
    push_text(&mut ops, "F1", 10.0, 50.0, 720.0, "jordan@vance.io | https://jordanvance.dev");

    // Draw embedded image at top-right (x=490..550, y=690..750)
    ops.push(Operation::new("q", vec![]));
    ops.push(Operation::new(
        "cm",
        vec![60.into(), 0.into(), 0.into(), 60.into(), 490.into(), 690.into()],
    ));
    ops.push(Operation::new("Do", vec![Object::Name(b"Im1".to_vec())]));
    ops.push(Operation::new("Q", vec![]));

    push_text(&mut ops, "F2", 13.0, 50.0, 650.0, "CERTIFICATIONS");

    // Draw 3x4 bordered table grid: x in [50, 200, 350, 450, 550], PDF y in [520, 550, 580, 610]
    let xs = [50.0_f32, 200.0, 350.0, 450.0, 550.0];
    let ys = [520.0_f32, 550.0, 580.0, 610.0];
    for r in 0..3 {
        for c in 0..4 {
            ops.push(Operation::new(
                "re",
                vec![
                    xs[c].into(),
                    ys[r].into(),
                    (xs[c + 1] - xs[c]).into(),
                    (ys[r + 1] - ys[r]).into(),
                ],
            ));
        }
    }
    ops.push(Operation::new("S", vec![]));

    // Populate table cells
    let table_data = [
        ["Credential", "Issuer", "Year", "Score"],
        ["AWS Solutions Architect", "Amazon", "2024", "940/1000"],
        ["CKA Kubernetes Admin", "CNCF", "2023", "91%"],
    ];
    for (r_idx, row) in table_data.iter().enumerate() {
        let cell_y = 592.0 - (r_idx as f32 * 30.0);
        let font = if r_idx == 0 { "F2" } else { "F1" };
        for (c_idx, val) in row.iter().enumerate() {
            push_text(&mut ops, font, 9.5, xs[c_idx] + 6.0, cell_y, val);
        }
    }

    let content = Content { operations: ops };
    let content_id = doc.add_object(Stream::new(dictionary! {}, content.encode().unwrap()));

    let link_id = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Link",
        "Rect" => vec![140.into(), 715.into(), 260.into(), 732.into()],
        "A" => dictionary! { "S" => "URI", "URI" => Object::string_literal("https://jordanvance.dev") },
    });

    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Contents" => content_id,
        "Annots" => vec![link_id.into()],
        "Resources" => dictionary! {
            "Font" => dictionary! {
                "F1" => font_regular_id,
                "F2" => font_bold_id,
            },
            "XObject" => dictionary! {
                "Im1" => img_xobj_id,
            }
        },
    });

    let pages = dictionary! {
        "Type" => "Pages",
        "Kids" => vec![page_id.into()],
        "Count" => 1,
    };
    doc.objects.insert(pages_id, Object::Dictionary(pages));
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);

    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

fn build_rich_docx_bytes() -> Vec<u8> {
    let mut png_bytes = Vec::new();
    let img = RgbImage::from_pixel(32, 32, Rgb([30, 120, 220]));
    DynamicImage::ImageRgb8(img)
        .write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
        .unwrap();

    let mut buf = Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut buf);
        let opts = SimpleFileOptions::default();

        zip.start_file("[Content_Types].xml", opts).unwrap();
        zip.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Default Extension="png" ContentType="image/png"/>
</Types>"#,
        )
        .unwrap();

        zip.start_file("docProps/core.xml", opts).unwrap();
        zip.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties"
                   xmlns:dc="http://purl.org/dc/elements/1.1/">
  <dc:title>Alex Chen Resume</dc:title>
  <dc:creator>Alex Chen</dc:creator>
</cp:coreProperties>"#,
        )
        .unwrap();

        zip.start_file("word/styles.xml", opts).unwrap();
        zip.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:style w:type="paragraph" w:styleId="Title">
    <w:name w:val="Title"/>
    <w:rPr><w:b/><w:sz w:val="40"/></w:rPr>
  </w:style>
  <w:style w:type="paragraph" w:styleId="Heading1">
    <w:name w:val="heading 1"/>
    <w:rPr><w:b/><w:sz w:val="28"/></w:rPr>
  </w:style>
  <w:style w:type="paragraph" w:styleId="Heading2">
    <w:name w:val="heading 2"/>
    <w:rPr><w:b/><w:sz w:val="24"/></w:rPr>
  </w:style>
</w:styles>"#,
        )
        .unwrap();

        zip.start_file("word/numbering.xml", opts).unwrap();
        zip.write_all(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:abstractNum w:abstractNumId="1">
    <w:lvl w:ilvl="0"><w:numFmt w:val="bullet"/><w:lvlText w:val="•"/></w:lvl>
    <w:lvl w:ilvl="1"><w:numFmt w:val="bullet"/><w:lvlText w:val="◦"/></w:lvl>
  </w:abstractNum>
  <w:num w:numId="1"><w:abstractNumId w:val="1"/></w:num>
</w:numbering>"#.as_bytes(),
        )
        .unwrap();

        zip.start_file("word/_rels/document.xml.rels", opts).unwrap();
        zip.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="mailto:alex.chen@rustmail.dev" TargetMode="External"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://www.linkedin.com/in/alexchen" TargetMode="External"/>
  <Relationship Id="rIdImg1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/avatar.png"/>
</Relationships>"#,
        )
        .unwrap();

        zip.start_file("word/media/avatar.png", opts).unwrap();
        zip.write_all(&png_bytes).unwrap();

        zip.start_file("word/header1.xml", opts).unwrap();
        zip.write_all(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:p><w:r><w:t>Curriculum Vitae — Alex Chen</w:t></w:r></w:p>
</w:hdr>"#.as_bytes(),
        )
        .unwrap();

        zip.start_file("word/footer1.xml", opts).unwrap();
        zip.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<w:ftr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:p><w:r><w:t>Page 1 of 1</w:t></w:r></w:p>
</w:ftr>"#,
        )
        .unwrap();

        zip.start_file("word/document.xml", opts).unwrap();
        zip.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
            xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
            xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr><w:pStyle w:val="Title"/></w:pPr>
      <w:r><w:t>Alex Chen</w:t></w:r>
    </w:p>
    <w:p>
      <w:r>
        <w:drawing>
          <wp:inline>
            <wp:extent cx="609600" cy="609600"/>
            <wp:docPr id="1" name="Profile Photo" descr="Candidate Avatar"/>
            <a:graphic><a:graphicData><a:blip r:embed="rIdImg1"/></a:graphicData></a:graphic>
          </wp:inline>
        </w:drawing>
      </w:r>
    </w:p>
    <w:p>
      <w:r><w:t>Austin, TX | +1-512-555-0144 | </w:t></w:r>
      <w:hyperlink r:id="rId1"><w:r><w:t>alex.chen@rustmail.dev</w:t></w:r></w:hyperlink>
      <w:r><w:t> | </w:t></w:r>
      <w:hyperlink r:id="rId2"><w:r><w:t>LinkedIn Profile</w:t></w:r></w:hyperlink>
      <w:r><w:t> | </w:t></w:r>
      <w:fldSimple w:instr='HYPERLINK "https://github.com/alexchen"'><w:r><w:t>GitHub</w:t></w:r></w:fldSimple>
    </w:p>
    <w:p>
      <w:pPr><w:pStyle w:val="Heading1"/></w:pPr>
      <w:r><w:t>EXPERIENCE</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr><w:pStyle w:val="Heading2"/></w:pPr>
      <w:r><w:t>Principal Backend Engineer | VortexDB | Mar 2022 - Present</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr>
      <w:r><w:t>Designed zero-copy storage engine; throughput increased 3.4x, CPU down 28%.</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr><w:numPr><w:ilvl w:val="1"/><w:numId w:val="1"/></w:numPr></w:pPr>
      <w:r><w:t>Implemented io_uring async WAL with CRC32C checksums &amp; crash recovery.</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr><w:pStyle w:val="Heading1"/></w:pPr>
      <w:r><w:t>TECHNICAL SKILLS</w:t></w:r>
    </w:p>
    <w:tbl>
      <w:tblPr><w:tblBorders/></w:tblPr>
      <w:tr>
        <w:trPr><w:tblHeader/></w:trPr>
        <w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr><w:p><w:r><w:t>Core Stack Matrix</w:t></w:r></w:p></w:tc>
      </w:tr>
      <w:tr>
        <w:tc><w:tcPr><w:vMerge w:val="restart"/></w:tcPr><w:p><w:r><w:t>Backend</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>Rust, Tokio, Axum</w:t></w:r></w:p></w:tc>
      </w:tr>
      <w:tr>
        <w:tc><w:tcPr><w:vMerge/></w:tcPr><w:p><w:r><w:t/></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>PostgreSQL, Redis, Kafka</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
    <w:p>
      <w:pPr><w:pStyle w:val="Heading1"/></w:pPr>
      <w:r><w:t>VOLUNTEERING</w:t></w:r>
    </w:p>
    <w:p>
      <w:r><w:t>RustConf Mentor, 2023 - 2025; reviewed 18 first-time contributor PRs.</w:t></w:r>
    </w:p>
  </w:body>
</w:document>"#,
        )
        .unwrap();

        zip.finish().unwrap();
    }
    buf.into_inner()
}

#[tokio::test]
async fn test_multicolumn_pdf_reading_order_and_zero_loss() {
    let pdf_bytes = build_multicolumn_pdf_bytes();
    let tmp = TempDir::new().unwrap();
    let opts = ParseOptions {
        output_dir: Some(tmp.path().to_path_buf()),
        include_base64: false,
        use_llm: false,
    };

    let result = parse_bytes(&pdf_bytes, Some("elena_resume.pdf"), &opts)
        .await
        .expect("Failed to parse multi-column PDF");

    assert_eq!(result.raw_document.input_format, InputFormat::Pdf);
    assert_eq!(result.raw_document.page_count, 1);
    assert_eq!(
        result.raw_document.metadata.author.as_deref(),
        Some("Elena Rostova")
    );

    let page = &result.raw_document.pages[0];
    assert!(
        page.column_count >= 2,
        "Expected multi-column detection, got {}",
        page.column_count
    );

    // Verify reading order: left column SKILLS -> EDUCATION -> LANGUAGES appear BEFORE right column EXPERIENCE
    let full = &result.raw_document.verbatim_full_text;
    let skills_pos = full.find("SKILLS").expect("Missing SKILLS");
    let edu_pos = full.find("EDUCATION").expect("Missing EDUCATION");
    let lang_pos = full.find("LANGUAGES").expect("Missing LANGUAGES");
    let exp_pos = full.find("EXPERIENCE").expect("Missing EXPERIENCE");
    assert!(
        skills_pos < edu_pos && edu_pos < lang_pos && lang_pos < exp_pos,
        "Columns scrambled in reading order:\n{full}"
    );

    // Verify exact verbatim punctuation preservation
    assert!(
        full.contains("• Architected low-latency parser in Rust; reduced p99 latency by 42.5%, saving $1.2M/yr."),
        "Punctuation or bullet altered in verbatim_full_text:\n{full}"
    );

    // Verify bounding boxes and reading order indices on all blocks
    let mut flat = Vec::new();
    collect_blocks_flat(&page.blocks, &mut flat);
    assert!(!flat.is_empty());
    for (idx, blk) in flat.iter().enumerate() {
        assert_eq!(blk.reading_order, idx);
        assert_eq!(blk.page_number, 1);
        assert!(blk.bbox[2] >= blk.bbox[0]);
        assert!(blk.bbox[3] >= blk.bbox[1]);
    }

    // Verify clickable links & contact info
    assert_eq!(
        result.parsed_resume.contact_info.name.as_deref(),
        Some("Elena Rostova")
    );
    assert_eq!(
        result.parsed_resume.contact_info.email.as_deref(),
        Some("elena.rostova@example.com")
    );
    assert!(result
        .parsed_resume
        .contact_info
        .links
        .iter()
        .any(|l| l.link_type == LinkType::GitHub && l.url.contains("github.com/erostova")));
    assert!(result
        .parsed_resume
        .contact_info
        .links
        .iter()
        .any(|l| l.link_type == LinkType::Mailto));

    // Verify semantic sections + unclassified catch-all
    assert!(!result.parsed_resume.skills.categories.is_empty());
    assert!(!result.parsed_resume.experience.is_empty());
    assert_eq!(result.parsed_resume.experience[0].bullets.len(), 2);
    assert!(!result.parsed_resume.education.is_empty());
    assert!(
        result
            .parsed_resume
            .unclassified_sections
            .iter()
            .any(|s| s.heading.as_deref() == Some("LANGUAGES")
                && s.raw_text.contains("Spanish (Fluent)")),
        "Unclassified section LANGUAGES missing"
    );

    // Verify CLI/pipeline saved parsed_resume.json
    assert!(tmp.path().join("parsed_resume.json").is_file());
}

#[tokio::test]
async fn test_pdf_with_bordered_table_embedded_image_and_hyperlinks() {
    let pdf_bytes = build_table_image_links_pdf_bytes();
    let tmp = TempDir::new().unwrap();
    let opts = ParseOptions {
        output_dir: Some(tmp.path().to_path_buf()),
        include_base64: true,
        use_llm: false,
    };

    let result = parse_bytes(&pdf_bytes, Some("table_img.pdf"), &opts)
        .await
        .expect("Failed to parse PDF with table & image");

    // Verify table extraction
    assert_eq!(result.raw_document.all_tables.len(), 1);
    let tbl = &result.raw_document.all_tables[0];
    assert!(tbl.has_borders);
    assert_eq!(tbl.row_count, 3);
    assert_eq!(tbl.col_count, 4);
    assert_eq!(
        tbl.headers,
        vec!["Credential", "Issuer", "Year", "Score"]
    );
    assert_eq!(
        tbl.rows[1],
        vec!["AWS Solutions Architect", "Amazon", "2024", "940/1000"]
    );
    assert_eq!(tbl.rows[2], vec!["CKA Kubernetes Admin", "CNCF", "2023", "91%"]);
    assert_eq!(result.parsed_resume.tables.len(), 1);

    // Verify embedded image extraction + file save + Base64
    assert_eq!(result.raw_document.all_images.len(), 1);
    let img = &result.raw_document.all_images[0];
    assert_eq!(img.width_px, 20);
    assert_eq!(img.height_px, 20);
    assert!(img.base64_data.as_ref().map(|b| !b.is_empty()).unwrap_or(false));
    let saved = img.saved_path.as_ref().expect("Image path should be saved");
    assert!(std::path::Path::new(saved).is_file());

    // Verify portfolio hyperlink mapped
    assert!(result
        .raw_document
        .all_links
        .iter()
        .any(|l| l.url == "https://jordanvance.dev"));
}

#[tokio::test]
async fn test_docx_nested_tables_lists_media_and_hyperlinks() {
    let docx_bytes = build_rich_docx_bytes();
    let tmp = TempDir::new().unwrap();
    let opts = ParseOptions {
        output_dir: Some(tmp.path().to_path_buf()),
        include_base64: true,
        use_llm: false,
    };

    let result = parse_bytes(&docx_bytes, Some("alex_chen.docx"), &opts)
        .await
        .expect("Failed to parse rich DOCX");

    assert_eq!(result.raw_document.input_format, InputFormat::Docx);
    assert_eq!(result.raw_document.parser_backend, "docx-ooxml");
    assert_eq!(
        result.raw_document.metadata.title.as_deref(),
        Some("Alex Chen Resume")
    );

    let mut flat = Vec::new();
    collect_blocks_flat(&result.raw_document.pages[0].blocks, &mut flat);

    // Header & Footer captured
    assert!(flat
        .iter()
        .any(|b| b.block_type == BlockType::Header && b.text.contains("Curriculum Vitae")));
    assert!(flat
        .iter()
        .any(|b| b.block_type == BlockType::Footer && b.text.contains("Page 1 of 1")));

    // Nested list items preserved in tree
    let parent_li = flat
        .iter()
        .find(|b| b.block_type == BlockType::ListItem && b.text.contains("zero-copy storage engine"))
        .expect("Missing level-0 bullet");
    assert_eq!(parent_li.list_level, Some(0));
    assert!(
        parent_li
            .children
            .iter()
            .any(|c| c.block_type == BlockType::ListItem
                && c.list_level == Some(1)
                && c.text.contains("io_uring async WAL")),
        "Nested ilvl=1 list item was not nested under ilvl=0 parent"
    );

    // Hyperlinks (mailto, LinkedIn, GitHub fldSimple)
    assert!(result
        .raw_document
        .all_links
        .iter()
        .any(|l| l.link_type == LinkType::Mailto && l.url == "mailto:alex.chen@rustmail.dev"));
    assert!(result
        .raw_document
        .all_links
        .iter()
        .any(|l| l.link_type == LinkType::LinkedIn && l.anchor_text == "LinkedIn Profile"));
    assert!(result
        .raw_document
        .all_links
        .iter()
        .any(|l| l.link_type == LinkType::GitHub && l.url == "https://github.com/alexchen"));

    // Table with gridSpan=2 and vMerge
    assert_eq!(result.raw_document.all_tables.len(), 1);
    let tbl = &result.raw_document.all_tables[0];
    assert_eq!(tbl.row_count, 3);
    assert_eq!(tbl.col_count, 2);
    assert!(tbl
        .cells
        .iter()
        .any(|c| c.text == "Core Stack Matrix" && c.col_span == 2));
    assert!(tbl
        .cells
        .iter()
        .any(|c| c.text == "Backend" && c.row_span == 2));

    // Embedded media saved from word/media/avatar.png
    assert_eq!(result.raw_document.all_images.len(), 1);
    let img = &result.raw_document.all_images[0];
    assert_eq!(img.width_px, 32);
    assert_eq!(img.height_px, 32);
    assert_eq!(img.alt_text.as_deref(), Some("Candidate Avatar"));
    assert!(std::path::Path::new(img.saved_path.as_ref().unwrap()).is_file());

    // Custom section preserved in unclassified_sections
    assert!(result
        .parsed_resume
        .unclassified_sections
        .iter()
        .any(|s| s.heading.as_deref() == Some("VOLUNTEERING")
            && s.raw_text.contains("RustConf Mentor, 2023 - 2025; reviewed 18")));
}

#[tokio::test]
async fn test_scanned_image_resume_png_and_webp() {
    // Generate synthetic scanned image resume (600x800 white background with crisp dark lines)
    let mut img = RgbImage::from_pixel(600, 800, Rgb([255, 255, 255]));
    for x in 40..400 {
        for y in 40..64 {
            img.put_pixel(x, y, Rgb([20, 20, 20]));
        }
    }
    let dyn_img = DynamicImage::ImageRgb8(img);

    // Verify preprocessing doesn't distort dimensions below expectations
    let pre = OcrEngineWrapper::preprocess_for_ocr(&dyn_img);
    assert!(pre.width() >= 600);

    let mut png_bytes = Vec::new();
    dyn_img
        .write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
        .unwrap();

    let tmp = TempDir::new().unwrap();
    let opts = ParseOptions {
        output_dir: Some(tmp.path().to_path_buf()),
        include_base64: true,
        use_llm: false,
    };

    let png_res = parse_bytes(&png_bytes, Some("scanned_resume.png"), &opts)
        .await
        .expect("Failed to parse PNG image resume");
    assert_eq!(png_res.raw_document.input_format, InputFormat::Image);
    assert!(png_res.raw_document.pages[0].is_scanned);
    assert_eq!(png_res.raw_document.all_images.len(), 1);
    assert_eq!(png_res.raw_document.all_images[0].width_px, 600);
    assert_eq!(png_res.raw_document.all_images[0].height_px, 800);
    assert!(png_res.raw_document.all_images[0].base64_data.is_some());
    assert!(std::path::Path::new(
        png_res.raw_document.all_images[0]
            .saved_path
            .as_ref()
            .unwrap()
    )
    .is_file());

    // Test WebP format support
    let mut webp_bytes = Vec::new();
    dyn_img
        .write_to(&mut Cursor::new(&mut webp_bytes), ImageFormat::WebP)
        .unwrap();
    let webp_res = parse_bytes(&webp_bytes, Some("scanned_resume.webp"), &opts)
        .await
        .expect("Failed to parse WebP image resume");
    assert_eq!(webp_res.raw_document.input_format, InputFormat::Image);
    assert_eq!(webp_res.raw_document.all_images[0].format, "webp");
}

#[tokio::test]
async fn test_axum_http_parse_and_health_endpoints() {
    let app = build_router(AppState::default(), 25);

    // 1. GET / upload UI and GET /health
    let index_req = Request::builder().uri("/").body(Body::empty()).unwrap();
    let index_resp = app.clone().oneshot(index_req).await.unwrap();
    assert_eq!(index_resp.status(), StatusCode::OK);

    let health_req = Request::builder()
        .uri("/health")
        .body(Body::empty())
        .unwrap();
    let health_resp = app.clone().oneshot(health_req).await.unwrap();
    assert_eq!(health_resp.status(), StatusCode::OK);

    // 2. POST /parse with multipart/form-data
    let docx_bytes = build_rich_docx_bytes();
    let boundary = "----ResumeParserBoundary7244";
    let mut body_bytes = Vec::new();
    write!(
        body_bytes,
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"alex_chen.docx\"\r\nContent-Type: application/vnd.openxmlformats-officedocument.wordprocessingml.document\r\n\r\n"
    )
    .unwrap();
    body_bytes.extend_from_slice(&docx_bytes);
    write!(
        body_bytes,
        "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"include_base64\"\r\n\r\nfalse\r\n--{boundary}--\r\n"
    )
    .unwrap();

    let parse_req = Request::builder()
        .method("POST")
        .uri("/parse")
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body_bytes))
        .unwrap();

    let parse_resp = app.oneshot(parse_req).await.unwrap();
    assert_eq!(parse_resp.status(), StatusCode::OK);

    let resp_bytes = parse_resp.into_body().collect().await.unwrap().to_bytes();
    let parsed: ResumeParseOutput = serde_json::from_slice(&resp_bytes).unwrap();
    assert_eq!(parsed.parsed_resume.contact_info.name.as_deref(), Some("Alex Chen"));
    assert_eq!(parsed.raw_document.all_tables.len(), 1);
    assert_eq!(parsed.raw_document.all_images.len(), 1);
    assert!(parsed.raw_document.all_images[0].base64_data.is_none());
}

#[test]
fn test_cli_parse_command_creates_output_json_and_images() {
    let tmp = TempDir::new().unwrap();
    let input_path = tmp.path().join("sample_resume.docx");
    let out_dir = tmp.path().join("cli_out");
    std::fs::write(&input_path, build_rich_docx_bytes()).unwrap();

    let bin = env!("CARGO_BIN_EXE_resume-parser");
    let output = std::process::Command::new(bin)
        .arg("parse")
        .arg(&input_path)
        .arg("--output")
        .arg(&out_dir)
        .output()
        .expect("Failed to execute resume-parser binary");

    assert!(
        output.status.success(),
        "CLI exited with {:?}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );

    let parsed_stdout: ResumeParseOutput =
        serde_json::from_slice(&output.stdout).expect("CLI stdout was not valid ResumeParseOutput JSON");
    assert_eq!(
        parsed_stdout.parsed_resume.contact_info.name.as_deref(),
        Some("Alex Chen")
    );
    assert!(out_dir.join("parsed_resume.json").is_file());
    assert!(out_dir.join("images").join("p1_img1.png").is_file());
}
