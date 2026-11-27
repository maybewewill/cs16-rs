//! GAP-293: untrusted `.mdl` / `.spr` headers must not drive allocation or arithmetic.
//!
//! Every fixture is a few hundred bytes whose header claims gigabytes. Before the fix these
//! either aborted the process (`Vec::with_capacity` / `vec!` of a header count) or looped for
//! billions of iterations; a test that returns at all therefore proves nothing was allocated
//! from the header, and the assertions pin which error each file gets.

use cs_assets::mdl::{MdlError, StudioModel, studio_bounds};
use cs_assets::spr::{GoldSrcSprite, SprError};

fn put_i32(buf: &mut [u8], at: usize, v: i32) {
    buf[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

/// A zeroed IDST v10 header of `len` bytes (at least 244).
fn base_mdl(len: usize) -> Vec<u8> {
    let mut d = vec![0u8; len.max(244)];
    d[0..4].copy_from_slice(b"IDST");
    put_i32(&mut d, 4, 10);
    d
}

// Header field offsets (`studiohdr_t`).
const NUM_BONES: usize = 140;
const BONE_INDEX: usize = 144;
const NUM_CONTROLLERS: usize = 148;
const NUM_HITBOXES: usize = 156;
const NUM_SEQ: usize = 164;
const SEQ_INDEX: usize = 168;
const NUM_SEQGROUPS: usize = 172;
const NUM_TEXTURES: usize = 180;
const TEXTURE_INDEX: usize = 184;
const NUM_SKINREF: usize = 192;
const NUM_SKINFAMILIES: usize = 196;
const SKIN_INDEX: usize = 200;
const NUM_BODYPARTS: usize = 204;
const BODYPART_INDEX: usize = 208;
const NUM_ATTACHMENTS: usize = 212;

#[test]
fn gap_293_mdl_table_counts_far_beyond_the_file_fail_fast_without_allocating() {
    for (field, name) in [
        (NUM_CONTROLLERS, "controllers"),
        (NUM_HITBOXES, "hitboxes"),
        (NUM_ATTACHMENTS, "attachments"),
        (NUM_TEXTURES, "textures"),
        (NUM_BODYPARTS, "bodyparts"),
    ] {
        let mut d = base_mdl(400);
        put_i32(&mut d, field, i32::MAX);
        let err = StudioModel::parse(&d).expect_err(name);
        assert!(
            matches!(err, MdlError::Truncated(_)),
            "{name}: expected a bounds error, got {err}"
        );
    }
    let mut d = base_mdl(400);
    put_i32(&mut d, NUM_BONES, i32::MAX);
    assert!(matches!(StudioModel::parse(&d), Err(MdlError::TooLarge(_))));
    let mut d = base_mdl(400);
    put_i32(&mut d, NUM_SEQ, i32::MAX);
    assert!(matches!(StudioModel::parse(&d), Err(MdlError::TooLarge(_))));
    // Sequence groups and the skin table are read as far as the file goes, as before.
    let mut d = base_mdl(400);
    put_i32(&mut d, NUM_SEQGROUPS, i32::MAX);
    put_i32(&mut d, NUM_SKINREF, i32::MAX);
    put_i32(&mut d, NUM_SKINFAMILIES, i32::MAX);
    put_i32(&mut d, SKIN_INDEX, 300);
    let model = StudioModel::parse(&d).expect("an empty model with oversized soft counts");
    assert!(model.bones.is_empty());
    assert!(model.seq_groups.len() <= 400 / 104);
}

#[test]
fn gap_293_mdl_offsets_that_wrap_a_32_bit_usize_are_rejected() {
    // `index + count * stride` wraps to a small number in 32-bit arithmetic:
    // 0x4000_0001 * 4 == 4 (mod 2^32), and i32::MAX offsets sit next to the wrap.
    let mut d = base_mdl(400);
    put_i32(&mut d, NUM_BODYPARTS, 0x4000_0001);
    put_i32(&mut d, BODYPART_INDEX, i32::MAX);
    assert!(StudioModel::parse(&d).is_err());
    let mut d = base_mdl(400);
    put_i32(&mut d, NUM_BONES, 1);
    put_i32(&mut d, BONE_INDEX, i32::MAX);
    assert!(StudioModel::parse(&d).is_err());
    let mut d = base_mdl(400);
    put_i32(&mut d, NUM_TEXTURES, 1);
    put_i32(&mut d, TEXTURE_INDEX, i32::MAX - 40);
    assert!(StudioModel::parse(&d).is_err());
    let mut b = base_mdl(400);
    put_i32(&mut b, NUM_BONES, i32::MAX);
    assert!(studio_bounds(&b).is_none());
}

/// One bone, one sequence of `frames` frames whose animation table sits at 600.
fn one_sequence_model(frames: i32, blends: i32) -> Vec<u8> {
    let mut d = base_mdl(1000);
    put_i32(&mut d, NUM_BONES, 1);
    put_i32(&mut d, BONE_INDEX, 244);
    put_i32(&mut d, NUM_SEQ, 1);
    put_i32(&mut d, SEQ_INDEX, 244 + 112);
    let seq = 244 + 112;
    d[seq..seq + 4].copy_from_slice(b"idle");
    put_i32(&mut d, seq + 56, frames);
    put_i32(&mut d, seq + 120, blends);
    put_i32(&mut d, seq + 124, 600);
    d
}

#[test]
fn gap_293_sequence_frame_count_cannot_expand_past_the_decode_budget() {
    let ok = StudioModel::parse(&one_sequence_model(30, 1)).expect("a normal sequence parses");
    assert_eq!(ok.sequences[0].bone_anims[0].frames.len(), 30);
    // 2^31-1 frames x 24 bytes would be 48 GiB: refused before the `vec!`.
    let err = StudioModel::parse(&one_sequence_model(i32::MAX, 1)).unwrap_err();
    assert!(matches!(err, MdlError::TooLarge(_)), "{err}");
    // blends x frames multiply: still refused, not allocated.
    let err = StudioModel::parse(&one_sequence_model(1 << 20, 8)).unwrap_err();
    assert!(matches!(err, MdlError::TooLarge(_)), "{err}");
}

/// A model with `n` textures of `w` x `h` whose headers all point at one pixel block.
fn aliased_textures(n: usize, w: i32, h: i32) -> Vec<u8> {
    let pix = (w as usize) * (h as usize);
    let tex_table = 244usize;
    let pix_off = tex_table + n * 80;
    let mut d = base_mdl(pix_off + pix + 768);
    put_i32(&mut d, NUM_TEXTURES, n as i32);
    put_i32(&mut d, TEXTURE_INDEX, tex_table as i32);
    for i in 0..n {
        let t = tex_table + i * 80;
        put_i32(&mut d, t + 68, w);
        put_i32(&mut d, t + 72, h);
        put_i32(&mut d, t + 76, pix_off as i32);
    }
    d
}

#[test]
fn gap_293_texture_dimensions_and_aliased_pixel_totals_are_capped() {
    let ok = StudioModel::parse(&aliased_textures(2, 64, 64)).expect("small textures parse");
    assert_eq!(ok.textures.len(), 2);
    assert_eq!(ok.textures[0].rgba.len(), 64 * 64 * 4);
    // A texture edge above 4096 is refused, even when the file is large enough to hold it.
    let err = StudioModel::parse(&aliased_textures(1, 4097, 1)).unwrap_err();
    assert!(matches!(err, MdlError::TooLarge(_)), "{err}");
    // Absurd dimensions: refused without the product ever being formed.
    let mut d = aliased_textures(1, 8, 8);
    put_i32(&mut d, 244 + 68, i32::MAX);
    put_i32(&mut d, 244 + 72, i32::MAX);
    assert!(matches!(StudioModel::parse(&d), Err(MdlError::TooLarge(_))));
    // Two 4096 x 4096 headers sharing one 16 MiB block: the second one tips the pixel total.
    let err = StudioModel::parse(&aliased_textures(2, 4096, 4096)).unwrap_err();
    assert!(matches!(err, MdlError::TooLarge(_)), "{err}");
}

#[test]
fn gap_293_sequences_sharing_one_event_table_cannot_multiply_it() {
    // 4000 sequences, each claiming every 76-byte slot of the file as an event.
    let seqs = 4000usize;
    let seq_off = 244usize;
    let mut d = base_mdl(seq_off + seqs * 176);
    put_i32(&mut d, NUM_SEQ, seqs as i32);
    put_i32(&mut d, SEQ_INDEX, seq_off as i32);
    for i in 0..seqs {
        let at = seq_off + i * 176;
        put_i32(&mut d, at + 48, i32::MAX); // numevents
        put_i32(&mut d, at + 52, 0); // eventindex: the start of the file
    }
    let err = StudioModel::parse(&d).unwrap_err();
    assert!(matches!(err, MdlError::TooLarge(_)), "{err}");
}

#[test]
fn gap_293_bodyparts_sharing_one_submodel_table_cannot_multiply_it() {
    let parts = 1000usize;
    let models = 100usize;
    let bp_off = 244usize;
    let model_off = bp_off + parts * 76;
    let mut d = base_mdl(model_off + models * 112);
    put_i32(&mut d, NUM_BODYPARTS, parts as i32);
    put_i32(&mut d, BODYPART_INDEX, bp_off as i32);
    for i in 0..parts {
        let at = bp_off + i * 76;
        put_i32(&mut d, at + 64, models as i32);
        put_i32(&mut d, at + 72, model_off as i32);
    }
    let err = StudioModel::parse(&d).unwrap_err();
    assert!(matches!(err, MdlError::TooLarge(_)), "{err}");
}

#[test]
fn gap_293_submodels_sharing_one_vertex_table_cannot_multiply_it() {
    // One bodypart, 200 submodels, each claiming the same ~1 MB vertex table (80000 vertices).
    let models = 200usize;
    let bp_off = 244usize;
    let model_off = bp_off + 76;
    let vert_off = model_off + models * 112;
    let verts = 80_000usize;
    let mut d = base_mdl(vert_off + verts * 12);
    put_i32(&mut d, NUM_BODYPARTS, 1);
    put_i32(&mut d, BODYPART_INDEX, bp_off as i32);
    put_i32(&mut d, bp_off + 64, models as i32);
    put_i32(&mut d, bp_off + 72, model_off as i32);
    for i in 0..models {
        let at = model_off + i * 112;
        put_i32(&mut d, at + 80, verts as i32);
        put_i32(&mut d, at + 88, vert_off as i32);
    }
    let err = StudioModel::parse(&d).unwrap_err();
    assert!(matches!(err, MdlError::TooLarge(_)), "{err}");
}

#[test]
fn gap_293_external_group_sequences_share_one_decode_allowance() {
    // Six sequences of group 1 all point at one animation table of an `IDSQ` file; each asks
    // for 800 000 frames of its one bone (19 MB): fine alone, too much together.
    let seqs = 6usize;
    let bone_off = 244usize;
    let seq_off = bone_off + 112;
    let sg_off = seq_off + seqs * 176;
    let mut main = base_mdl(sg_off + 2 * 104);
    put_i32(&mut main, NUM_BONES, 1);
    put_i32(&mut main, BONE_INDEX, bone_off as i32);
    put_i32(&mut main, NUM_SEQ, seqs as i32);
    put_i32(&mut main, SEQ_INDEX, seq_off as i32);
    put_i32(&mut main, NUM_SEQGROUPS, 2);
    put_i32(&mut main, 176, sg_off as i32); // seqgroupindex
    let name = b"models/t01.mdl";
    main[sg_off + 104 + 32..sg_off + 104 + 32 + name.len()].copy_from_slice(name);
    for i in 0..seqs {
        let at = seq_off + i * 176;
        put_i32(&mut main, at + 56, 800_000); // numframes
        put_i32(&mut main, at + 120, 1); // numblends
        put_i32(&mut main, at + 124, 100); // animindex, in the group file
        put_i32(&mut main, at + 156, 1); // seqgroup
    }
    let mut group = vec![0u8; 200];
    group[0..4].copy_from_slice(b"IDSQ");
    put_i32(&mut group, 4, 10);

    let vfs = cs_vfs::Vfs::from_memory([
        ("models/t.mdl".to_string(), main),
        ("models/t01.mdl".to_string(), group),
    ]);
    let model = StudioModel::load(&vfs, "models/t.mdl").expect("the model loads");
    let decoded = model
        .sequences
        .iter()
        .filter(|s| !s.bone_anims.is_empty())
        .count();
    assert_eq!(
        decoded, 5,
        "5 x 800000 entries fit the 4M allowance, the 6th does not; a fresh allowance per sequence would decode all 6"
    );
}

fn spr_header(frames: i32) -> Vec<u8> {
    let mut d = Vec::new();
    d.extend_from_slice(b"IDSP");
    for v in [2i32, 0, 0, 0, 16, 16, frames, 0, 0] {
        d.extend_from_slice(&v.to_le_bytes());
    }
    d.extend_from_slice(&2u16.to_le_bytes());
    d.extend_from_slice(&[10, 20, 30, 40, 50, 60]);
    d
}

#[test]
fn gap_293_spr_frame_count_and_dimensions_are_not_trusted() {
    // A header that announces 2^31 frames in a 60-byte file has none and allocates nothing.
    let sprite = GoldSrcSprite::parse(&spr_header(i32::MAX)).expect("no frames are present");
    assert!(sprite.frames.is_empty());

    let frame = |w: i32, h: i32, pixels: usize| {
        let mut d = spr_header(1);
        d.extend_from_slice(&0i32.to_le_bytes());
        for v in [0i32, 0, w, h] {
            d.extend_from_slice(&v.to_le_bytes());
        }
        d.extend(std::iter::repeat_n(1u8, pixels));
        d
    };
    let ok = GoldSrcSprite::parse(&frame(4, 4, 16)).expect("a 4x4 frame");
    assert_eq!(ok.frames[0].rgba.len(), 4 * 4 * 4);
    for (w, h) in [(5000, 1), (1, 5000), (i32::MAX, i32::MAX), (65536, 65536)] {
        let err = GoldSrcSprite::parse(&frame(w, h, 64)).unwrap_err();
        assert!(matches!(err, SprError::TooLarge(_)), "{w}x{h}: {err}");
    }
    // A group whose interval table runs past the file.
    let mut d = spr_header(1);
    d.extend_from_slice(&1i32.to_le_bytes());
    d.extend_from_slice(&i32::MAX.to_le_bytes());
    let err = GoldSrcSprite::parse(&d).unwrap_err();
    assert!(matches!(err, SprError::Truncated(_)), "{err}");
}

fn retail_models_dir() -> Option<std::path::PathBuf> {
    let vfs = cs_vfs::Vfs::discover(None, cs_vfs::VfsConfig::default()).ok()?;
    let dir = vfs.root().join("cstrike");
    dir.is_dir().then_some(dir)
}

fn walk(dir: &std::path::Path, ext: &str, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk(&path, ext, out);
        } else if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case(ext))
        {
            out.push(path);
        }
    }
}

/// The limits must not reject any model or sprite the retail game ships.
#[test]
fn gap_293_retail_models_and_sprites_hit_no_new_limit() {
    let Some(root) = retail_models_dir() else {
        assert!(
            std::env::var("CS16_REQUIRE_RETAIL").as_deref() != Ok("1"),
            "CS16_REQUIRE_RETAIL=1 but no retail game directory was found"
        );
        eprintln!("SKIPPED: retail game not found");
        return;
    };
    let mut mdls = Vec::new();
    walk(&root.join("models"), "mdl", &mut mdls);
    let mut sprs = Vec::new();
    walk(&root.join("sprites"), "spr", &mut sprs);
    assert!(
        !mdls.is_empty() && !sprs.is_empty(),
        "retail assets expected under {root:?}"
    );
    let mut parsed = 0usize;
    for path in &mdls {
        let bytes = std::fs::read(path).unwrap();
        if bytes.len() < 8 || &bytes[0..4] != b"IDST" {
            continue; // IDSQ sequence groups
        }
        match StudioModel::parse(&bytes) {
            Err(MdlError::TooLarge(what)) => panic!("{path:?} newly rejected: {what}"),
            Ok(_) => parsed += 1,
            Err(_) => {}
        }
    }
    for path in &sprs {
        let bytes = std::fs::read(path).unwrap();
        if let Err(SprError::TooLarge(what)) = GoldSrcSprite::parse(&bytes) {
            panic!("{path:?} newly rejected: {what}");
        }
    }
    assert!(parsed > 50, "only {parsed} retail models parsed");
}
