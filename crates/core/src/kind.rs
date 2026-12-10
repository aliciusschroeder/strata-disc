//! File categories derived from extensions (and a few special names).

use rustc_hash::FxHashMap;
use std::sync::OnceLock;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum Kind {
    Other = 0,
    Video,
    Image,
    Audio,
    Archive,
    Installer,
    DiskImage,
    Model,
    Code,
    Binary,
    Document,
    Data,
    Database,
    Log,
    Font,
    System,
}

impl Kind {
    pub const ALL: [Kind; 16] = [
        Kind::Other,
        Kind::Video,
        Kind::Image,
        Kind::Audio,
        Kind::Archive,
        Kind::Installer,
        Kind::DiskImage,
        Kind::Model,
        Kind::Code,
        Kind::Binary,
        Kind::Document,
        Kind::Data,
        Kind::Database,
        Kind::Log,
        Kind::Font,
        Kind::System,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Kind::Other => "Other",
            Kind::Video => "Video",
            Kind::Image => "Images",
            Kind::Audio => "Audio",
            Kind::Archive => "Archives",
            Kind::Installer => "Installers & packages",
            Kind::DiskImage => "Disk & VM images",
            Kind::Model => "ML models",
            Kind::Code => "Source code",
            Kind::Binary => "Programs & libraries",
            Kind::Document => "Documents",
            Kind::Data => "Datasets & data files",
            Kind::Database => "Databases",
            Kind::Log => "Logs & dumps",
            Kind::Font => "Fonts",
            Kind::System => "System files",
        }
    }

    pub fn from_u8(v: u8) -> Kind {
        Kind::ALL.get(v as usize).copied().unwrap_or(Kind::Other)
    }
}

const TABLE: &[(Kind, &str)] = &[
    (Kind::Video, "mp4 mkv mov avi wmv flv webm m4v mpg mpeg m2ts mts 3gp vob ogv divx f4v rmvb asf"),
    (Kind::Image, "jpg jpeg png gif bmp tif tiff webp heic heif cr2 cr3 nef arw dng orf rw2 raf psd psb svg ico avif jxl exr hdr tga dds kra xcf ai eps jfif"),
    (Kind::Audio, "mp3 wav flac aac ogg opus m4a wma aiff aif alac mid midi ape wv dsf dff m4b caf"),
    (Kind::Archive, "zip 7z rar tar gz tgz bz2 xz zst zstd lz4 lzma cab tbz2 txz arj lzh z whl nupkg crate gem egg tar.gz cpio sz br"),
    (Kind::Installer, "msi msix msixbundle appx appxbundle msp msu dmg pkg deb rpm apk aab ipa snap flatpak appimage xapk"),
    (Kind::DiskImage, "iso img vhd vhdx avhd avhdx vmdk vdi qcow qcow2 wim esd swm hdd vmem vmsn vmss sav nvram bin.vhd ova ovf raw dsk"),
    (Kind::Model, "safetensors gguf ggml ggjt ckpt pt pth onnx tflite keras mlmodel mlpackage engine trt nemo llamafile mar params pdparams pdmodel caffemodel"),
    (Kind::Code, "rs py pyi js ts tsx jsx mjs cjs c h cpp hpp cc hh cxx cs java kt kts go rb php swift m mm scala lua sh bash zsh fish ps1 psm1 psd1 bat cmd sql html htm css scss sass less vue svelte yaml yml toml xml ipynb r jl dart ex exs erl hrl hs ml mli fs fsx clj cljs zig nim pl pm groovy gradle cmake mk dockerfile tf hcl proto graphql gql astro sol vb vbs asm s glsl hlsl wgsl cu cuh ino md mdx rst ini cfg conf env lock"),
    (Kind::Binary, "exe dll sys so dylib a lib o obj pdb node wasm class jar pyd pyc pyo ocx drv efi mui cpl scr com elf ko bundle framework rlib rmeta lnk pch"),
    (Kind::Document, "pdf doc docx xls xlsx xlsm ppt pptx odt ods odp rtf txt epub mobi azw azw3 djvu one pages key numbers tex bib chm xps oxps vsdx pub"),
    (Kind::Data, "csv tsv parquet arrow feather json jsonl ndjson npy npz pkl pickle h5 hdf5 hdf nc mat avro orc msgpack bson lance tfrecord rec idx tsv.gz safetensors.index joblib zarr geojson shp dbf las laz ply obj.gz stl glb gltf fbx blend usd usdz pcd uasset umap uexp ubulk ucas utoc udd ddp"),
    (Kind::Database, "db sqlite sqlite3 mdb accdb ldf mdf ndf edb sdf wal shm frm ibd myd myi duckdb realm ldb sst kdbx db-wal db-shm sqlite-wal sqlite-shm"),
    (Kind::Log, "log etl evtx dmp mdmp hdmp trace jfr hprof blf regtrans-ms old bak tmp temp crdownload part partial"),
    (Kind::Font, "ttf otf ttc woff woff2 fon eot pfb"),
];

fn table() -> &'static FxHashMap<&'static str, Kind> {
    static T: OnceLock<FxHashMap<&'static str, Kind>> = OnceLock::new();
    T.get_or_init(|| {
        let mut m = FxHashMap::default();
        for (k, list) in TABLE {
            for e in list.split_ascii_whitespace() {
                m.entry(e).or_insert(*k);
            }
        }
        m
    })
}

/// Classify a lowercase extension (without dot).
pub fn kind_of_ext(ext: &str) -> Kind {
    table().get(ext).copied().unwrap_or(Kind::Other)
}

/// Returns the lowercase extension of a file name as a byte range, or None.
/// Names starting with a dot and containing no other dot have no extension.
pub fn ext_range(name: &[u8]) -> Option<(usize, usize)> {
    let pos = memchr::memrchr(b'.', name)?;
    if pos == 0 || pos + 1 >= name.len() {
        return None;
    }
    let len = name.len() - pos - 1;
    if len > 16 {
        return None;
    }
    Some((pos + 1, name.len()))
}

/// Special full-name classification for well-known system files.
pub fn kind_of_special_name(name: &str) -> Option<Kind> {
    let lower = name.to_ascii_lowercase();
    match lower.as_str() {
        "pagefile.sys" | "hiberfil.sys" | "swapfile.sys" | "dumpstack.log" | "dumpstack.log.tmp" | "$mft" | "$mftmirr" | "$logfile" | "$bitmap" | "$boot" | "$secure"
        | "$upcase" | "$usnjrnl" | "$attrdef" | "$volume" | "$badclus" | "$quota" | "$objid" | "$reparse" | "memory.dmp" => Some(Kind::System),
        _ => None,
    }
}
