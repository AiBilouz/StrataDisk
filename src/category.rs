/// Semantic file classification and curated dark-mode jewel color palette.

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FileCategory {
    Code = 0,
    Media = 1,
    Images = 2,
    Archives = 3,
    Executables = 4,
    Documents = 5,
    DataAnd3D = 6,
    System = 7,
    Other = 8,
}

impl FileCategory {
    pub const ALL: [FileCategory; 9] = [
        FileCategory::Code,
        FileCategory::Media,
        FileCategory::Images,
        FileCategory::Archives,
        FileCategory::Executables,
        FileCategory::Documents,
        FileCategory::DataAnd3D,
        FileCategory::System,
        FileCategory::Other,
    ];

    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }

    pub const fn label(self) -> &'static str {
        match self {
            FileCategory::Code => "Code & Dev",
            FileCategory::Media => "Video & Audio",
            FileCategory::Images => "Images & Art",
            FileCategory::Archives => "Archives",
            FileCategory::Executables => "Apps & Binaries",
            FileCategory::Documents => "Documents",
            FileCategory::DataAnd3D => "Data & 3D",
            FileCategory::System => "System & Logs",
            FileCategory::Other => "Other Files",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            FileCategory::Code => "Code",
            FileCategory::Media => "Media",
            FileCategory::Images => "Images",
            FileCategory::Archives => "Archives",
            FileCategory::Executables => "Binaries",
            FileCategory::Documents => "Docs",
            FileCategory::DataAnd3D => "Data/3D",
            FileCategory::System => "System",
            FileCategory::Other => "Other",
        }
    }

    /// Returns `(top_argb, bottom_argb, accent_argb)` in a curated Swiss editorial mineral palette.
    pub const fn colors(self) -> (u32, u32, u32) {
        match self {
            // Prussian Slate Blue
            FileCategory::Code => (0xFF3E6485, 0xFF315270, 0xFF2B5275),
            // Burnt Terracotta
            FileCategory::Media => (0xFFC85A38, 0xFFAC492B, 0xFFB84323),
            // Botanical Forest Sage
            FileCategory::Images => (0xFF427E62, 0xFF346850, 0xFF2E6B4F),
            // Warm Ochre / Brass
            FileCategory::Archives => (0xFFC4862E, 0xFFA66F21, 0xFF9E6414),
            // Deep Rust Crimson
            FileCategory::Executables => (0xFFAD414B, 0xFF91333C, 0xFF9B2F39),
            // Muted Petrol Teal
            FileCategory::Documents => (0xFF38767D, 0xFF2B6066, 0xFF276168),
            // Dusty Plum / Mineral Slate-Violet
            FileCategory::DataAnd3D => (0xFF7D5375, 0xFF66415F, 0xFF6D4466),
            // Warm Taupe Stone
            FileCategory::System => (0xFF7A736A, 0xFF645E56, 0xFF6B645B),
            // Cool Clay Stone
            FileCategory::Other => (0xFF8C857B, 0xFF746E65, 0xFF736D64),
        }
    }

    #[inline]
    pub const fn accent(self) -> u32 {
        self.colors().2
    }
}

/// Extracts a lowercase ASCII extension without the leading dot (e.g. "rs", "png"), or empty string.
pub fn extract_extension_lower(name: &str) -> String {
    if let Some(dot) = name.rfind('.') {
        if dot > 0 && dot + 1 < name.len() {
            let ext = &name[dot + 1..];
            if ext.len() <= 16 {
                return ext.to_ascii_lowercase();
            }
        }
    }
    String::new()
}

/// Classifies a lowercase extension string into a semantic `FileCategory`.
pub fn classify_extension(ext: &str) -> FileCategory {
    match ext {
        // Code & development
        "rs" | "c" | "h" | "cpp" | "cc" | "cxx" | "hpp" | "cs" | "fs" | "go" | "java"
        | "kt" | "kts" | "scala" | "py" | "pyw" | "ipynb" | "js" | "mjs" | "cjs" | "ts"
        | "tsx" | "jsx" | "vue" | "svelte" | "php" | "rb" | "swift" | "dart" | "lua"
        | "zig" | "nim" | "ex" | "exs" | "erl" | "hs" | "ml" | "sh" | "bash" | "zsh"
        | "ps1" | "psm1" | "bat" | "cmd" | "html" | "htm" | "css" | "scss" | "sass"
        | "less" | "toml" | "yaml" | "yml" | "xml" | "ini" | "cfg" | "conf" | "gradle"
        | "cmake" | "makefile" | "lock" | "rlib" | "rmeta" | "d" | "rc" | "sln"
        | "csproj" | "vcxproj" | "pbxproj" | "proto" | "graphql" | "sql" | "asm" | "s" => {
            FileCategory::Code
        }

        // Video & Audio
        "mp4" | "mkv" | "mov" | "avi" | "wmv" | "webm" | "m4v" | "flv" | "mpeg" | "mpg"
        | "ts_vid" | "m2ts" | "vob" | "3gp" | "mp3" | "wav" | "flac" | "aac" | "ogg"
        | "opus" | "m4a" | "wma" | "aiff" | "mid" | "midi" => FileCategory::Media,

        // Images & Vector/Design
        "png" | "jpg" | "jpeg" | "jfif" | "gif" | "webp" | "bmp" | "ico" | "tif" | "tiff"
        | "svg" | "psd" | "ai" | "eps" | "heic" | "heif" | "avif" | "raw" | "cr2" | "nef"
        | "dng" | "dds" | "tga" | "exr" | "hdr" | "fig" | "xd" => FileCategory::Images,

        // Archives & Disk Images
        "zip" | "7z" | "rar" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "lz4" | "cab"
        | "iso" | "img" | "vhd" | "vhdx" | "vmdk" | "dmg" | "msi" | "msix" | "appx"
        | "nupkg" | "whl" | "jar" | "war" | "apk" | "aab" | "ipa" | "deb" | "rpm" => {
            FileCategory::Archives
        }

        // Executables, Libraries & Object Files
        "exe" | "dll" | "so" | "dylib" | "lib" | "a" | "o" | "obj" | "pdb" | "exp" | "com"
        | "scr" | "ocx" | "ax" | "wasm" | "node" | "pyd" | "class" | "pyc" | "pyo" => {
            FileCategory::Executables
        }

        // Documents & Fonts
        "pdf" | "doc" | "docx" | "rtf" | "odt" | "xls" | "xlsx" | "xlsm" | "ods" | "ppt"
        | "pptx" | "odp" | "txt" | "md" | "markdown" | "rst" | "tex" | "epub" | "mobi"
        | "pages" | "key" | "ttf" | "otf" | "woff" | "woff2" => FileCategory::Documents,

        // Data, Databases, ML Models & 3D Meshes
        "json" | "jsonl" | "ndjson" | "csv" | "tsv" | "parquet" | "arrow" | "feather"
        | "avro" | "db" | "sqlite" | "sqlite3" | "mdb" | "accdb" | "mdf" | "ldf" | "bak"
        | "bson" | "h5" | "hdf5" | "npy" | "npz" | "pkl" | "pickle" | "pt" | "pth" | "onnx"
        | "safetensors" | "gguf" | "bin" | "dat" | "stl" | "obj3d" | "ply" | "glb"
        | "gltf" | "fbx" | "blend" | "dae" | "3ds" | "step" | "stp" | "iges" | "dcm" => {
            FileCategory::DataAnd3D
        }

        // System, Drivers, Logs & Temp/Cache
        "sys" | "drv" | "inf" | "cat" | "mui" | "etl" | "evtx" | "dmp" | "log" | "tmp"
        | "temp" | "cache" | "swp" | "lnk" | "url" | "reg" | "pol" | "pf" | "manifest"
        | "idx" | "pack" => FileCategory::System,

        _ => FileCategory::Other,
    }
}
