use std::{env, fs, path::PathBuf};

fn main() {
    // GPUI's nested element builders can use more than the Windows linker default in debug builds.
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        println!("cargo:rustc-link-arg-bin=calmmd-gpui=/STACK:8388608");
        if env::var_os("CARGO_FEATURE_OKFGRAPH_LIBRARY").is_some() {
            bundle_openssl_runtime();
            bundle_onnxruntime_runtime();
            bundle_bobine_plugin();
        }
    }
}

fn bundle_bobine_plugin() {
    const KEY: &str = "CALMMD_OKFGRAPH_PDF_PLUGIN";
    println!("cargo:rerun-if-env-changed={KEY}");
    let configured = env::var_os(KEY).map(PathBuf::from);
    let from_venv = || {
        let venv = PathBuf::from(env::var_os("CALMMD_OKFGRAPH_VENV")?);
        for package in site_packages_dirs(&venv) {
            let path = package.join("okfgraph_pdf").join("okfgraph_pdf.dll");
            if path.is_file() {
                return Some(path);
            }
        }
        None
    };
    let Some(plugin) = configured.or_else(from_venv) else {
        return;
    };
    println!("cargo:rerun-if-changed={}", plugin.display());
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo build output directory"));
    let profile_name = env::var_os("PROFILE").expect("Cargo profile");
    let profile = out
        .ancestors()
        .find(|path| path.file_name() == Some(profile_name.as_os_str()))
        .expect("Cargo profile directory");
    copy_runtime_file(&plugin, &profile.join("okfgraph_pdf.dll"));
    println!(
        "cargo:warning=Bundled Bobine converter from {}",
        plugin.display()
    );
}

fn bundle_onnxruntime_runtime() {
    for variable in [
        "CALMMD_ORT_DYLIB_PATH",
        "ORT_DYLIB_PATH",
        "CALMMD_OKFGRAPH_VENV",
        "VIRTUAL_ENV",
        "CONDA_PREFIX",
    ] {
        println!("cargo:rerun-if-env-changed={variable}");
    }

    let target = env::var("TARGET").unwrap_or_default();
    if !target.contains("x86_64-pc-windows-msvc") {
        println!(
            "cargo:warning=ONNX Runtime bundling currently supports the x86_64 Windows venv layout; no runtime was bundled for {target}."
        );
        return;
    }

    let mut site_packages = Vec::new();
    for variable in ["CALMMD_OKFGRAPH_VENV", "VIRTUAL_ENV", "CONDA_PREFIX"] {
        if let Some(prefix) = env::var_os(variable) {
            site_packages.extend(site_packages_dirs(&PathBuf::from(prefix)));
        }
    }
    if let Some(path) =
        env::var_os("CALMMD_ORT_DYLIB_PATH").or_else(|| env::var_os("ORT_DYLIB_PATH"))
    {
        site_packages.extend(site_packages_for_dylib(&PathBuf::from(path)));
    }
    site_packages.sort();
    site_packages.dedup();

    let runtime = site_packages.iter().find_map(|site_packages| {
        let runtime = site_packages
            .join("onnxruntime")
            .join("capi")
            .join("onnxruntime.dll");
        runtime.is_file().then(|| {
            (
                runtime,
                site_packages.clone(),
                onnxruntime_version(site_packages),
            )
        })
    });
    let Some((runtime, site_packages, version)) = runtime else {
        println!(
            "cargo:warning=Could not find onnxruntime.dll. Set CALMMD_OKFGRAPH_VENV to a Python environment containing ONNX Runtime 1.31.x to bundle it."
        );
        return;
    };
    let Some(version) = version else {
        println!(
            "cargo:warning=Could not verify the ONNX Runtime version in {}; refusing to bundle it.",
            site_packages.display()
        );
        return;
    };
    if !version.starts_with("1.31.") {
        panic!(
            "CalmMD requires ONNX Runtime 1.31.x; {} contains {version}",
            site_packages.display()
        );
    }

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    let profile = env::var("PROFILE").expect("Cargo sets PROFILE");
    let profile_dir = out_dir
        .ancestors()
        .find(|path| path.file_name().and_then(|name| name.to_str()) == Some(profile.as_str()))
        .expect("Cargo OUT_DIR is nested under the target profile directory")
        .to_path_buf();
    let capi_dir = runtime.parent().expect("ONNX Runtime DLL has a parent");
    for name in ["onnxruntime.dll", "onnxruntime_providers_shared.dll"] {
        let source = capi_dir.join(name);
        if source.is_file() {
            copy_runtime_file(&source, &profile_dir.join(name));
        }
    }
    fs::write(
        profile_dir.join("onnxruntime.version"),
        format!("{version}\n"),
    )
    .expect("write the ONNX Runtime version marker");

    let package_dir = site_packages.join("onnxruntime");
    for (source_name, output_name) in [
        ("LICENSE", "onnxruntime.LICENSE.txt"),
        ("ThirdPartyNotices.txt", "onnxruntime.ThirdPartyNotices.txt"),
    ] {
        let source = package_dir.join(source_name);
        if source.is_file() {
            copy_runtime_file(&source, &profile_dir.join(output_name));
        }
    }
    println!(
        "cargo:warning=Bundled ONNX Runtime {version} from {}",
        runtime.display()
    );
}

fn site_packages_dirs(prefix: &std::path::Path) -> Vec<PathBuf> {
    let mut candidates = vec![
        prefix.join("Lib").join("site-packages"),
        prefix.join("lib").join("site-packages"),
    ];
    if let Ok(entries) = fs::read_dir(prefix.join("lib")) {
        candidates.extend(
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter_map(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("python"))
                        .then(|| path.join("site-packages"))
                }),
        );
    }
    candidates.retain(|path| path.is_dir());
    candidates
}

fn site_packages_for_dylib(dylib: &std::path::Path) -> Vec<PathBuf> {
    dylib
        .ancestors()
        .filter(|path| path.file_name().is_some_and(|name| name == "site-packages"))
        .map(PathBuf::from)
        .collect()
}

fn onnxruntime_version(site_packages: &std::path::Path) -> Option<String> {
    let entries = fs::read_dir(site_packages).ok()?;
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let name = path.file_name()?.to_string_lossy().to_lowercase();
        if !path.is_dir()
            || !(name.starts_with("onnxruntime-") || name.starts_with("onnxruntime_gpu-"))
            || !name.ends_with(".dist-info")
        {
            continue;
        }
        let metadata = fs::read_to_string(path.join("METADATA")).ok()?;
        if let Some(version) = metadata
            .lines()
            .find_map(|line| line.strip_prefix("Version:"))
            .map(str::trim)
        {
            return Some(version.to_owned());
        }
    }
    None
}

fn copy_runtime_file(source: &std::path::Path, destination: &std::path::Path) {
    if let Err(error) = fs::copy(source, destination) {
        // Windows may hold an in-use DLL open. An identical copy is already bundled.
        if let (Ok(source_bytes), Ok(existing_bytes)) = (fs::read(source), fs::read(destination)) {
            if source_bytes == existing_bytes {
                return;
            }
        }
        panic!(
            "Could not copy runtime file {} to {}: {error}",
            source.display(),
            destination.display()
        )
    }
}

fn bundle_openssl_runtime() {
    for variable in [
        "OPENSSL_DIR",
        "OPENSSL_LIB_DIR",
        "LIB",
        "PATH",
        "VCPKG_ROOT",
        "VCPKG_DEFAULT_TRIPLET",
    ] {
        println!("cargo:rerun-if-env-changed={variable}");
    }

    let mut bin_dirs = Vec::new();
    if let Some(root) = env::var_os("OPENSSL_DIR") {
        bin_dirs.push(PathBuf::from(root).join("bin"));
    }
    if let Some(lib_dir) = env::var_os("OPENSSL_LIB_DIR") {
        let lib_dir = PathBuf::from(lib_dir);
        if let Some(root) = lib_dir.parent() {
            bin_dirs.push(root.join("bin"));
        }
    }
    if let Some(lib_dirs) = env::var_os("LIB") {
        for lib_dir in env::split_paths(&lib_dirs) {
            if lib_dir
                .file_name()
                .is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case("lib"))
            {
                if let Some(root) = lib_dir.parent() {
                    bin_dirs.push(root.join("bin"));
                }
            }
        }
    }
    if let Some(root) = env::var_os("VCPKG_ROOT") {
        let triplet = env::var_os("VCPKG_DEFAULT_TRIPLET").unwrap_or_else(|| "x64-windows".into());
        bin_dirs.push(
            PathBuf::from(root)
                .join("installed")
                .join(triplet)
                .join("bin"),
        );
    }
    if let Some(path) = env::var_os("PATH") {
        bin_dirs.extend(env::split_paths(&path));
    }

    let dll_names = ["libssl-3-x64.dll", "libcrypto-3-x64.dll"];
    let Some(bin_dir) = bin_dirs
        .into_iter()
        .find(|dir| dll_names.iter().all(|name| dir.join(name).is_file()))
    else {
        println!(
            "cargo:warning=Could not locate OpenSSL 3 runtime DLLs to bundle. If the Windows build dynamically links OpenSSL, set OPENSSL_DIR to its installation root."
        );
        return;
    };

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    let profile = env::var("PROFILE").expect("Cargo sets PROFILE");
    let profile_dir = out_dir
        .ancestors()
        .find(|path| path.file_name().and_then(|name| name.to_str()) == Some(profile.as_str()))
        .expect("Cargo OUT_DIR is nested under the target profile directory")
        .to_path_buf();
    for name in dll_names {
        let source = bin_dir.join(name);
        let destination = profile_dir.join(name);
        if fs::canonicalize(&source).ok() == fs::canonicalize(&destination).ok() {
            continue;
        }
        copy_runtime_file(&source, &destination);
        println!("cargo:warning=Bundled {}", destination.display());
    }
}
