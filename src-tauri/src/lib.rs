// Learn more about Tauri commands at https://tauri.app/develop/calling-rust/
use std::{
    collections::hash_map::DefaultHasher,
    fs::{self, OpenOptions},
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use tauri::Manager;

mod canvas_persistence;
mod decode_arbiter;
mod native_video;

const MEDIA_CACHE_DIRS: [&str; 2] = ["image-previews", "video-thumbnails"];
const MEDIA_CACHE_MAX_BYTES: u64 = 512 * 1024 * 1024;
const MEDIA_CACHE_MAX_AGE_SECS: u64 = 90 * 24 * 60 * 60;
const MAX_IMAGE_PREVIEW_DIMENSION: u32 = 4096;
const MAX_IMAGE_PROBE_BATCH: usize = 64;
const THUMBNAIL_SEEK_OFFSETS: [&str; 2] = ["00:00:01", "0"];

static MEDIA_CACHE_HITS: AtomicU64 = AtomicU64::new(0);
static MEDIA_CACHE_MISSES: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct MediaCacheStats {
    total_bytes: u64,
    image_preview_bytes: u64,
    video_thumbnail_bytes: u64,
    file_count: u64,
    hits: u64,
    misses: u64,
    max_bytes: u64,
    max_age_days: u64,
}

#[derive(serde::Serialize)]
struct ImageProbe {
    path: String,
    width: u32,
    height: u32,
    size: u64,
}

// The frontend reads `frameRate`; without camelCase the field arrived as
// `frame_rate` and frame stepping silently fell back to 30 fps for every clip.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct MediaMetadata {
    width: u32,
    height: u32,
    duration: f64,
    frame_rate: f64,
    size: u64,
}

#[derive(serde::Deserialize)]
struct CropRatio {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    #[serde(rename = "boxWidth")]
    box_width: Option<f64>,
    #[serde(rename = "boxHeight")]
    box_height: Option<f64>,
}

pub(crate) fn validate_media_source_path<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    path: &str,
) -> Result<PathBuf, String> {
    validate_scoped_path(app, path, "Media source")
}

fn validate_scoped_path<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    path: &str,
    label: &str,
) -> Result<PathBuf, String> {
    let path = PathBuf::from(path);
    if !path.is_absolute() {
        return Err(format!("{label} path must be absolute"));
    }
    if !app.asset_protocol_scope().is_allowed(&path) {
        return Err(format!("{label} path is outside the application file scope"));
    }
    Ok(path)
}

fn validate_video_output_path<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    path: &str,
) -> Result<PathBuf, String> {
    let output_path = PathBuf::from(path);
    if !output_path.is_absolute() {
        return Err("Video output path must be absolute".to_string());
    }

    let scope = app.asset_protocol_scope();
    let exact_path_allowed = scope.is_allowed(&output_path);
    let dialog_path_before_mp4_suffix_allowed =
        output_path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("mp4"))
            && scope.is_allowed(output_path.with_extension(""));
    if !exact_path_allowed && !dialog_path_before_mp4_suffix_allowed {
        return Err("Video output path is outside the application file scope".to_string());
    }
    Ok(output_path)
}

#[tauri::command]
async fn probe_media<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    path: String,
) -> Result<MediaMetadata, String> {
    validate_media_source_path(&app, &path)?;
    tauri::async_runtime::spawn_blocking(move || probe_media_blocking(path))
        .await
        .map_err(|err| format!("Failed to probe media: {err}"))?
}

fn parse_frame_rate_value(value: &serde_json::Value) -> Option<f64> {
    let raw = value.as_str()?.trim();
    if raw.is_empty() || raw == "0/0" {
        return None;
    }

    if let Some((numerator, denominator)) = raw.split_once('/') {
        let numerator = numerator.trim().parse::<f64>().ok()?;
        let denominator = denominator.trim().parse::<f64>().ok()?;
        if denominator <= 0.0 {
            return None;
        }

        let frame_rate = numerator / denominator;
        return (frame_rate.is_finite() && frame_rate > 0.0).then_some(frame_rate);
    }

    let frame_rate = raw.parse::<f64>().ok()?;
    (frame_rate.is_finite() && frame_rate > 0.0).then_some(frame_rate)
}

fn media_file_label(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Media file".to_string())
}

fn probe_media_blocking(path: String) -> Result<MediaMetadata, String> {
    let metadata =
        fs::metadata(&path).map_err(|err| format!("Failed to read media file metadata: {err}"))?;
    let fallback = MediaMetadata {
        width: 1280,
        height: 720,
        duration: 0.0,
        frame_rate: 30.0,
        size: metadata.len(),
    };

    let output = match Command::new("ffprobe")
        .args([
            "-v",
            "quiet",
            "-select_streams",
            "v:0",
            "-print_format",
            "json",
            "-show_streams",
            "-show_entries",
            "stream=codec_type,width,height,duration,avg_frame_rate,r_frame_rate:stream_tags=DURATION",
            &path,
        ])
        .output()
    {
        Ok(output) => output,
        // ffprobe is an optional system tool: without it, fall back to default
        // dimensions rather than failing the import.
        Err(_) => return Ok(fallback),
    };

    // ffprobe ran but could not read the file: report it so the UI can warn
    // instead of silently importing a corrupt file as a 1280x720 video.
    if !output.status.success() {
        return Err(format!("{} could not be read as media", media_file_label(&path)));
    }

    let json: serde_json::Value = serde_json::from_slice(&output.stdout)
        .map_err(|_| format!("{} returned unreadable media metadata", media_file_label(&path)))?;

    let Some(stream) = json["streams"]
        .as_array()
        .and_then(|streams| streams.iter().find(|stream| stream["codec_type"] == "video"))
    else {
        return Err(format!("{} has no video stream", media_file_label(&path)));
    };

    Ok(MediaMetadata {
        width: stream["width"].as_u64().unwrap_or(fallback.width as u64) as u32,
        height: stream["height"].as_u64().unwrap_or(fallback.height as u64) as u32,
        duration: parse_duration_value(&stream["duration"])
            .or_else(|| parse_duration_value(&stream["tags"]["DURATION"]))
            .unwrap_or(fallback.duration),
        frame_rate: parse_frame_rate_value(&stream["avg_frame_rate"])
            .or_else(|| parse_frame_rate_value(&stream["r_frame_rate"]))
            .unwrap_or(fallback.frame_rate),
        size: fallback.size,
    })
}

#[tauri::command]
async fn probe_images<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    paths: Vec<String>,
) -> Result<Vec<ImageProbe>, String> {
    if paths.len() > MAX_IMAGE_PROBE_BATCH {
        return Err(format!("Image probe batch cannot exceed {MAX_IMAGE_PROBE_BATCH} files"));
    }
    for path in &paths {
        validate_media_source_path(&app, path)?;
    }
    tauri::async_runtime::spawn_blocking(move || {
        paths.into_iter().map(probe_image_blocking).collect::<Result<Vec<_>, _>>()
    })
    .await
    .map_err(|err| format!("Failed to probe images: {err}"))?
}

fn probe_image_blocking(path: String) -> Result<ImageProbe, String> {
    let metadata = fs::metadata(&path)
        .map_err(|err| format!("Failed to read image metadata for {path}: {err}"))?;
    let reader = image::ImageReader::open(&path)
        .map_err(|err| format!("Failed to open image {path}: {err}"))?
        .with_guessed_format()
        .map_err(|err| format!("Failed to detect image format for {path}: {err}"))?;
    let (width, height) = reader
        .into_dimensions()
        .map_err(|err| format!("Failed to read image dimensions for {path}: {err}"))?;

    Ok(ImageProbe { path, width, height, size: metadata.len() })
}

fn parse_duration_value(value: &serde_json::Value) -> Option<f64> {
    value.as_f64().or_else(|| value.as_str().and_then(parse_duration_string))
}

fn parse_duration_string(duration: &str) -> Option<f64> {
    if let Ok(seconds) = duration.parse() {
        return Some(seconds);
    }

    let mut parts = duration.split(':');
    let hours: f64 = parts.next()?.parse().ok()?;
    let minutes: f64 = parts.next()?.parse().ok()?;
    let seconds: f64 = parts.next()?.parse().ok()?;

    if parts.next().is_some() {
        return None;
    }

    Some(hours * 3600.0 + minutes * 60.0 + seconds)
}

fn media_cache_root<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Result<PathBuf, String> {
    app.path().app_cache_dir().map_err(|err| format!("Failed to locate app cache directory: {err}"))
}

fn media_cache_dir<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    name: &str,
) -> Result<PathBuf, String> {
    Ok(media_cache_root(app)?.join(name))
}

fn touch_cache_file(path: &Path) {
    if let Ok(metadata) = fs::metadata(path) {
        if let Ok(file) = OpenOptions::new().write(true).open(path) {
            let _ = file.set_len(metadata.len());
        }
    }
}

#[derive(Debug)]
struct MediaCacheFile {
    path: PathBuf,
    size: u64,
    modified: SystemTime,
    cache_name: String,
}

fn collect_media_cache_files(root: &Path) -> Vec<MediaCacheFile> {
    let mut files = Vec::new();
    for cache_name in MEDIA_CACHE_DIRS {
        let cache_dir = root.join(cache_name);
        let Ok(entries) = fs::read_dir(&cache_dir) else {
            continue;
        };

        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if !metadata.is_file() {
                continue;
            }
            files.push(MediaCacheFile {
                path,
                size: metadata.len(),
                modified: metadata.modified().unwrap_or(UNIX_EPOCH),
                cache_name: cache_name.to_string(),
            });
        }
    }
    files
}

fn prune_media_cache(root: &Path, max_bytes: u64, max_age_secs: u64) -> Result<(), String> {
    let now = SystemTime::now();
    let max_age = std::time::Duration::from_secs(max_age_secs);
    let mut files = collect_media_cache_files(root);

    for file in &files {
        let is_expired =
            now.duration_since(file.modified).map(|age| age > max_age).unwrap_or(false);
        if is_expired {
            fs::remove_file(&file.path).map_err(|err| {
                format!("Failed to remove expired media cache file {:?}: {err}", file.path)
            })?;
        }
    }

    files = collect_media_cache_files(root);
    let mut total_bytes = files.iter().map(|file| file.size).sum::<u64>();
    if total_bytes <= max_bytes {
        return Ok(());
    }

    files.sort_by_key(|file| file.modified);
    for file in files {
        if total_bytes <= max_bytes {
            break;
        }
        fs::remove_file(&file.path)
            .map_err(|err| format!("Failed to prune media cache file {:?}: {err}", file.path))?;
        total_bytes = total_bytes.saturating_sub(file.size);
    }

    Ok(())
}

fn media_cache_stats_for_root(root: &Path) -> MediaCacheStats {
    let mut stats = MediaCacheStats {
        hits: MEDIA_CACHE_HITS.load(Ordering::Relaxed),
        misses: MEDIA_CACHE_MISSES.load(Ordering::Relaxed),
        max_bytes: MEDIA_CACHE_MAX_BYTES,
        max_age_days: MEDIA_CACHE_MAX_AGE_SECS / (24 * 60 * 60),
        ..MediaCacheStats::default()
    };

    for file in collect_media_cache_files(root) {
        stats.total_bytes = stats.total_bytes.saturating_add(file.size);
        stats.file_count = stats.file_count.saturating_add(1);
        match file.cache_name.as_str() {
            "image-previews" => {
                stats.image_preview_bytes = stats.image_preview_bytes.saturating_add(file.size);
            }
            "video-thumbnails" => {
                stats.video_thumbnail_bytes = stats.video_thumbnail_bytes.saturating_add(file.size);
            }
            _ => {}
        }
    }

    stats
}

#[tauri::command]
async fn media_cache_stats<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
) -> Result<MediaCacheStats, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let root = media_cache_root(&app)?;
        Ok(media_cache_stats_for_root(&root))
    })
    .await
    .map_err(|err| format!("Failed to inspect media cache: {err}"))?
}

#[tauri::command]
async fn clear_media_cache<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
) -> Result<MediaCacheStats, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let root = media_cache_root(&app)?;
        for cache_name in MEDIA_CACHE_DIRS {
            let cache_dir = root.join(cache_name);
            if cache_dir.exists() {
                fs::remove_dir_all(&cache_dir)
                    .map_err(|err| format!("Failed to clear {cache_name} cache: {err}"))?;
            }
            fs::create_dir_all(&cache_dir)
                .map_err(|err| format!("Failed to recreate {cache_name} cache: {err}"))?;
        }
        MEDIA_CACHE_HITS.store(0, Ordering::Relaxed);
        MEDIA_CACHE_MISSES.store(0, Ordering::Relaxed);
        Ok(media_cache_stats_for_root(&root))
    })
    .await
    .map_err(|err| format!("Failed to clear media cache: {err}"))?
}

#[tauri::command]
async fn generate_video_thumbnail<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    path: String,
) -> Result<Option<String>, String> {
    validate_media_source_path(&app, &path)?;
    tauri::async_runtime::spawn_blocking(move || generate_video_thumbnail_blocking(app, path))
        .await
        .map_err(|err| format!("Failed to generate video thumbnail: {err}"))?
}

pub(crate) fn generate_video_thumbnail_blocking<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    path: String,
) -> Result<Option<String>, String> {
    let cache_root = media_cache_root(&app)?;
    let cache_dir = media_cache_dir(&app, "video-thumbnails")?;

    fs::create_dir_all(&cache_dir)
        .map_err(|err| format!("Failed to create thumbnail cache directory: {err}"))?;
    prune_media_cache(&cache_root, MEDIA_CACHE_MAX_BYTES, MEDIA_CACHE_MAX_AGE_SECS)?;

    let mut hasher = DefaultHasher::new();
    path.hash(&mut hasher);
    if let Ok(metadata) = fs::metadata(&path) {
        metadata.len().hash(&mut hasher);
        if let Ok(modified) = metadata.modified() {
            modified.hash(&mut hasher);
        }
    }

    let thumbnail_path = cache_dir.join(format!("{:x}.jpg", hasher.finish()));
    if thumbnail_path.exists() {
        MEDIA_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
        touch_cache_file(&thumbnail_path);
        return Ok(Some(thumbnail_path.to_string_lossy().into_owned()));
    }
    MEDIA_CACHE_MISSES.fetch_add(1, Ordering::Relaxed);

    let thumbnail_arg = thumbnail_path.to_str().ok_or("Thumbnail cache path is not valid UTF-8")?;
    // Prefer a frame one second in (skips black lead-in frames), but clips
    // shorter than that have no frame at 1 s: fall back to the first frame.
    for seek in THUMBNAIL_SEEK_OFFSETS {
        let output = Command::new("ffmpeg")
            .args([
                "-y",
                "-loglevel",
                "error",
                "-ss",
                seek,
                "-i",
                &path,
                "-vframes",
                "1",
                "-vf",
                "scale=320:-1",
                thumbnail_arg,
            ])
            .output();
        let wrote_frame = matches!(&output, Ok(result) if result.status.success())
            && fs::metadata(&thumbnail_path).is_ok_and(|metadata| metadata.len() > 0);
        if wrote_frame {
            prune_media_cache(&cache_root, MEDIA_CACHE_MAX_BYTES, MEDIA_CACHE_MAX_AGE_SECS)?;
            return Ok(Some(thumbnail_path.to_string_lossy().into_owned()));
        }
        let _ = fs::remove_file(&thumbnail_path);
        if output.is_err() {
            // ffmpeg is not installed; retrying with another offset cannot help.
            break;
        }
    }
    Ok(None)
}

#[tauri::command]
async fn generate_image_preview<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    path: String,
    max_dimension: u32,
) -> Result<Option<String>, String> {
    validate_media_source_path(&app, &path)?;
    tauri::async_runtime::spawn_blocking(move || {
        generate_image_preview_blocking(app, path, max_dimension)
    })
    .await
    .map_err(|err| format!("Failed to generate image preview: {err}"))?
}

pub(crate) fn generate_image_preview_blocking<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    path: String,
    max_dimension: u32,
) -> Result<Option<String>, String> {
    if !(1..=MAX_IMAGE_PREVIEW_DIMENSION).contains(&max_dimension) {
        return Err(format!(
            "Image preview size must be between 1 and {MAX_IMAGE_PREVIEW_DIMENSION} pixels"
        ));
    }

    let cache_root = media_cache_root(&app)?;
    let cache_dir = media_cache_dir(&app, "image-previews")?;

    fs::create_dir_all(&cache_dir)
        .map_err(|err| format!("Failed to create image preview cache directory: {err}"))?;
    prune_media_cache(&cache_root, MEDIA_CACHE_MAX_BYTES, MEDIA_CACHE_MAX_AGE_SECS)?;

    let mut hasher = DefaultHasher::new();
    path.hash(&mut hasher);
    max_dimension.hash(&mut hasher);
    if let Ok(metadata) = fs::metadata(&path) {
        metadata.len().hash(&mut hasher);
        if let Ok(modified) = metadata.modified() {
            modified.hash(&mut hasher);
        }
    }

    let preview_path = cache_dir.join(format!("{:x}-{max_dimension}.png", hasher.finish()));
    if preview_path.exists() {
        MEDIA_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
        touch_cache_file(&preview_path);
        return Ok(Some(preview_path.to_string_lossy().into_owned()));
    }
    MEDIA_CACHE_MISSES.fetch_add(1, Ordering::Relaxed);

    let reader = image::ImageReader::open(&path)
        .map_err(|err| format!("Failed to open image for preview: {err}"))?
        .with_guessed_format()
        .map_err(|err| format!("Failed to detect image format for preview: {err}"))?;
    let image =
        reader.decode().map_err(|err| format!("Failed to decode image for preview: {err}"))?;
    let preview = image.resize(max_dimension, max_dimension, image::imageops::FilterType::Triangle);

    preview
        .save_with_format(&preview_path, image::ImageFormat::Png)
        .map_err(|err| format!("Failed to save image preview: {err}"))?;
    prune_media_cache(&cache_root, MEDIA_CACHE_MAX_BYTES, MEDIA_CACHE_MAX_AGE_SECS)?;

    Ok(Some(preview_path.to_string_lossy().into_owned()))
}

#[tauri::command]
async fn request_decode<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    arbiter: tauri::State<'_, decode_arbiter::DecodeArbiter>,
    item_id: String,
    path: String,
    lod: u32,
    generation: u64,
    priority: decode_arbiter::DecodePriority,
) -> Result<Option<String>, String> {
    let path = validate_media_source_path(&app, &path)?;
    arbiter
        .request_decode(item_id, path, lod, generation, priority)
        .await
        .map(|path| path.map(|path| path.to_string_lossy().into_owned()))
}

#[tauri::command]
async fn save_media_screenshot<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    path: String,
    media_type: String,
    output_directory: Option<String>,
    current_time: Option<f64>,
    crop: CropRatio,
) -> Result<String, String> {
    validate_media_source_path(&app, &path)?;
    if let Some(output_directory) = output_directory.as_deref() {
        validate_scoped_path(&app, output_directory, "Screenshot output directory")?;
    }
    if media_type != "video" && media_type != "image" {
        return Err("Media type must be either video or image".to_string());
    }
    tauri::async_runtime::spawn_blocking(move || {
        save_media_screenshot_blocking(path, media_type, output_directory, current_time, crop)
    })
    .await
    .map_err(|err| format!("Failed to save screenshot: {err}"))?
}

#[tauri::command]
async fn export_video<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    path: String,
    output_path: String,
    crop: CropRatio,
    start_time: Option<f64>,
    end_time: Option<f64>,
) -> Result<String, String> {
    validate_media_source_path(&app, &path)?;
    validate_video_output_path(&app, &output_path)?;
    tauri::async_runtime::spawn_blocking(move || {
        export_video_blocking(path, output_path, crop, start_time, end_time)
    })
    .await
    .map_err(|err| format!("Failed to export video: {err}"))?
}

fn save_media_screenshot_blocking(
    path: String,
    media_type: String,
    output_directory: Option<String>,
    current_time: Option<f64>,
    crop: CropRatio,
) -> Result<String, String> {
    let metadata = probe_media_blocking(path.clone())?;
    let source_width = metadata.width.max(1);
    let source_height = metadata.height.max(1);
    let (crop_x, crop_y, crop_width, crop_height) = crop_pixels(&crop, source_width, source_height);
    let crop_filter = format!("crop={crop_width}:{crop_height}:{crop_x}:{crop_y}");

    let output_dir = output_directory
        .filter(|directory| !directory.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| Path::new(&path).parent().map(Path::to_path_buf))
        .ok_or("Failed to choose a screenshot output directory")?;

    fs::create_dir_all(&output_dir)
        .map_err(|err| format!("Failed to create screenshot directory: {err}"))?;

    let output_path = output_dir.join(screenshot_filename(&path)?);
    let output_path_str =
        output_path.to_str().ok_or("Screenshot output path is not valid UTF-8")?;

    let mut args = vec!["-y".to_string(), "-loglevel".to_string(), "error".to_string()];
    if media_type == "video" {
        let seconds = current_time.unwrap_or(0.0);
        args.push("-ss".to_string());
        args.push(format!("{:.3}", if seconds.is_finite() { seconds.max(0.0) } else { 0.0 }));
    }
    args.push("-i".to_string());
    args.push(path);
    args.push("-frames:v".to_string());
    args.push("1".to_string());
    args.push("-vf".to_string());
    args.push(crop_filter);
    args.push(output_path_str.to_string());

    let output = Command::new("ffmpeg")
        .args(args)
        .output()
        .map_err(|err| format!("Failed to run ffmpeg: {err}"))?;

    if output.status.success() {
        Ok(output_path.to_string_lossy().into_owned())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        if detail.is_empty() {
            Err("ffmpeg failed to save the screenshot".to_string())
        } else {
            Err(format!("ffmpeg failed to save the screenshot: {detail}"))
        }
    }
}

fn export_video_blocking(
    path: String,
    output_path: String,
    crop: CropRatio,
    start_time: Option<f64>,
    end_time: Option<f64>,
) -> Result<String, String> {
    if output_path.trim().is_empty() {
        return Err("Choose an export location".to_string());
    }

    if path == output_path {
        return Err("Choose an export location that is different from the source video".to_string());
    }

    let metadata = probe_media_blocking(path.clone())?;
    let source_width = metadata.width.max(1);
    let source_height = metadata.height.max(1);
    let (crop_x, crop_y, crop_width, crop_height) = crop_pixels(&crop, source_width, source_height);
    let should_crop =
        crop_x > 0 || crop_y > 0 || crop_width < source_width || crop_height < source_height;
    let mut video_filters = Vec::new();

    if should_crop {
        video_filters.push(format!("crop={crop_width}:{crop_height}:{crop_x}:{crop_y}"));
    }

    if crop_width % 2 != 0 || crop_height % 2 != 0 {
        video_filters.push("scale=trunc(iw/2)*2:trunc(ih/2)*2".to_string());
    }
    video_filters.push("format=yuv420p".to_string());

    let output_path = PathBuf::from(output_path);
    if let Some(parent) = output_path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .map_err(|err| format!("Failed to create export directory: {err}"))?;
    }

    let output_path_str = output_path.to_str().ok_or("Export output path is not valid UTF-8")?;

    let start = start_time.filter(|seconds| seconds.is_finite()).map(|seconds| seconds.max(0.0));
    let duration = match (start, end_time.filter(|seconds| seconds.is_finite())) {
        (Some(start), Some(end)) if end > start => Some(end - start),
        _ => None,
    };

    let mut args = vec!["-y".to_string(), "-loglevel".to_string(), "error".to_string()];

    if let Some(start) = start {
        args.push("-ss".to_string());
        args.push(format!("{start:.3}"));
    }

    args.push("-i".to_string());
    args.push(path);

    if let Some(duration) = duration {
        args.push("-t".to_string());
        args.push(format!("{duration:.3}"));
    }

    args.extend([
        "-map".to_string(),
        "0:v:0".to_string(),
        "-map".to_string(),
        "0:a?".to_string(),
        "-vf".to_string(),
        video_filters.join(","),
        "-c:v".to_string(),
        "libx264".to_string(),
        "-preset".to_string(),
        "veryfast".to_string(),
        "-crf".to_string(),
        "20".to_string(),
        "-c:a".to_string(),
        "aac".to_string(),
        "-b:a".to_string(),
        "192k".to_string(),
        "-movflags".to_string(),
        "+faststart".to_string(),
        output_path_str.to_string(),
    ]);

    let output = Command::new("ffmpeg")
        .args(args)
        .output()
        .map_err(|err| format!("Failed to run ffmpeg: {err}"))?;

    if output.status.success() {
        Ok(output_path.to_string_lossy().into_owned())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        if detail.is_empty() {
            Err("ffmpeg failed to export the video".to_string())
        } else {
            Err(format!("ffmpeg failed to export the video: {detail}"))
        }
    }
}

fn crop_pixels(crop: &CropRatio, source_width: u32, source_height: u32) -> (u32, u32, u32, u32) {
    let (source_x, source_y, visible_source_width, visible_source_height) =
        cover_crop_source_rect(crop, source_width, source_height);

    let x = (source_x + crop.x.clamp(0.0, 1.0) * visible_source_width).floor().max(0.0) as u32;
    let y = (source_y + crop.y.clamp(0.0, 1.0) * visible_source_height).floor().max(0.0) as u32;
    let x = x.min(source_width - 1);
    let y = y.min(source_height - 1);
    let width = (crop.width.clamp(0.0, 1.0) * visible_source_width).round() as u32;
    let height = (crop.height.clamp(0.0, 1.0) * visible_source_height).round() as u32;
    let width = width.max(1).min(source_width.saturating_sub(x).max(1));
    let height = height.max(1).min(source_height.saturating_sub(y).max(1));

    (x, y, width, height)
}

fn cover_crop_source_rect(
    crop: &CropRatio,
    source_width: u32,
    source_height: u32,
) -> (f64, f64, f64, f64) {
    let source_width = source_width as f64;
    let source_height = source_height as f64;
    let box_width =
        crop.box_width.filter(|value| value.is_finite() && *value > 0.0).unwrap_or(source_width);
    let box_height =
        crop.box_height.filter(|value| value.is_finite() && *value > 0.0).unwrap_or(source_height);
    let source_aspect = source_width / source_height;
    let box_aspect = box_width / box_height;

    if source_aspect > box_aspect {
        let visible_source_width = source_height * box_aspect;
        let source_x = (source_width - visible_source_width) / 2.0;

        (source_x, 0.0, visible_source_width, source_height)
    } else {
        let visible_source_height = source_width / box_aspect;
        let source_y = (source_height - visible_source_height) / 2.0;

        (0.0, source_y, source_width, visible_source_height)
    }
}

fn screenshot_filename(path: &str) -> Result<String, String> {
    let stem = Path::new(path).file_stem().and_then(|stem| stem.to_str()).unwrap_or("media");
    let sanitized_stem: String = stem
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                character
            } else {
                '_'
            }
        })
        .collect();
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|err| format!("System clock is before Unix epoch: {err}"))?
        .as_millis();

    Ok(format!("{sanitized_stem}-screenshot-{timestamp}.png"))
}

pub fn manage_native_video_state<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    if app.try_state::<native_video::NativeVideoState>().is_none() {
        app.manage(native_video::NativeVideoState::new(app));
    }
}

/// Manages the preview decode arbiter (also used by IPC tests, where mock
/// builds do not run `setup`).
pub fn manage_decode_arbiter<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    if app.try_state::<decode_arbiter::DecodeArbiter>().is_none() {
        let max_parallel = std::thread::available_parallelism()
            .map(|threads| threads.get().saturating_sub(1).clamp(1, 4))
            .unwrap_or(2);
        app.manage(decode_arbiter::DecodeArbiter::spawn(app.clone(), max_parallel));
    }
}

#[cfg(target_os = "macos")]
fn configure_system_macos_window_frame<R: tauri::Runtime>(
    app: &tauri::App<R>,
) -> tauri::Result<()> {
    use tauri::Manager;

    if let Some(window) = app.get_webview_window("main") {
        window.set_decorations(true)?;
        window.set_shadow(true)?;
        window.set_title_bar_style(tauri::TitleBarStyle::Overlay)?;
    }

    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn configure_tauri_builder<R: tauri::Runtime>(builder: tauri::Builder<R>) -> tauri::Builder<R> {
    builder
        .setup(|app| {
            #[cfg(all(debug_assertions, feature = "tauri-plugin-wdio-webdriver"))]
            if let Ok(directory) = std::env::var("SIGMA_DESKTOP_FIXTURE_DIR") {
                use tauri_plugin_fs::FsExt;
                let directory = PathBuf::from(directory).canonicalize()?;
                let temp = std::env::temp_dir().canonicalize()?;
                if !directory.starts_with(&temp)
                    || !directory
                        .file_name()
                        .is_some_and(|name| name.to_string_lossy().starts_with("sigma-desktop-"))
                {
                    return Err("invalid desktop fixture directory".into());
                }
                for name in ["canvas.json", "fixture.png", "fixture.mp4"] {
                    let path = directory.join(name);
                    app.fs_scope().allow_file(&path)?;
                    app.asset_protocol_scope().allow_file(&path)?;
                }
            }
            // Test builds only: read access to the media corpus and generated
            // failure fixtures for desktop-tests/media-corpus.ts.
            #[cfg(all(debug_assertions, feature = "tauri-plugin-wdio-webdriver"))]
            if let Ok(directories) = std::env::var("SIGMA_DESKTOP_MEDIA_DIRS") {
                let temp = std::env::temp_dir().canonicalize()?;
                for directory in std::env::split_paths(&directories) {
                    let directory = directory.canonicalize()?;
                    let is_corpus = directory.ends_with("fixtures/clips");
                    let is_fault_dir = directory.starts_with(&temp)
                        && directory.file_name().is_some_and(|name| {
                            name.to_string_lossy().starts_with("sigma-desktop-media-")
                        });
                    if !directory.is_dir() || !(is_corpus || is_fault_dir) {
                        return Err("invalid desktop media directory".into());
                    }
                    app.asset_protocol_scope().allow_directory(&directory, true)?;
                }
            }
            #[cfg(target_os = "macos")]
            configure_system_macos_window_frame(app)?;

            let app_handle = app.handle().clone();
            app.manage(native_video::NativeVideoState::new(&app_handle));
            manage_decode_arbiter(&app_handle);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            canvas_persistence::save_canvas_atomic,
            probe_media,
            probe_images,
            media_cache_stats,
            clear_media_cache,
            generate_video_thumbnail,
            generate_image_preview,
            request_decode,
            save_media_screenshot,
            export_video,
            native_video::commands::native_video_get_profile,
            native_video::commands::native_video_update_manifest,
            native_video::commands::native_video_stop_all,
            native_video::commands::native_video_subscribe_frames,
            native_video::commands::native_video_subscribe_telemetry,
            native_video::commands::native_video_record_frontend_metrics,
            native_video::commands::native_video_reset_profile,
            native_video::commands::native_video_run_base_case_probe
        ])
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default();
    #[cfg(all(debug_assertions, feature = "tauri-plugin-wdio-webdriver"))]
    let builder = builder.plugin(tauri_plugin_wdio_webdriver::init());
    configure_tauri_builder(
        builder
            .plugin(tauri_plugin_os::init())
            .plugin(tauri_plugin_dialog::init())
            .plugin(tauri_plugin_fs::init())
            .plugin(tauri_plugin_persisted_scope::init())
            .plugin(tauri_plugin_shell::init())
            .plugin(tauri_plugin_opener::init()),
    )
    .run(tauri::generate_context!())
    .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command_available(command: &str) -> bool {
        Command::new(command)
            .arg("-version")
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false)
    }

    fn crop(x: f64, y: f64, width: f64, height: f64, box_width: f64, box_height: f64) -> CropRatio {
        CropRatio { x, y, width, height, box_width: Some(box_width), box_height: Some(box_height) }
    }

    fn unique_temp_dir(name: &str) -> PathBuf {
        let test_id = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock should be after Unix epoch")
            .as_nanos();
        std::env::temp_dir().join(format!("sigma-{name}-{}-{test_id}", std::process::id()))
    }

    #[test]
    fn media_commands_require_paths_from_the_runtime_scope() {
        let app = tauri::test::mock_app();
        let scope = app.asset_protocol_scope();
        let root = unique_temp_dir("media-scope");
        let selected_source = root.join("selected.mov");
        let unselected_source = root.join("unselected.mov");
        let selected_output = root.join("export");
        let suffixed_output = root.join("export.mp4");

        scope.allow_file(&selected_source).expect("allow selected source");
        scope.allow_file(&selected_output).expect("allow selected output");

        assert_eq!(
            validate_media_source_path(app.handle(), selected_source.to_str().expect("UTF-8 path"))
                .expect("selected source should be allowed"),
            selected_source
        );
        assert!(validate_media_source_path(
            app.handle(),
            unselected_source.to_str().expect("UTF-8 path")
        )
        .is_err());
        assert!(validate_media_source_path(app.handle(), "relative.mov").is_err());
        assert_eq!(
            validate_video_output_path(app.handle(), suffixed_output.to_str().expect("UTF-8 path"))
                .expect("the UI may append an MP4 suffix to the selected path"),
            suffixed_output
        );
    }

    #[test]
    fn media_cache_stats_counts_preview_and_thumbnail_bytes() {
        let root = unique_temp_dir("media-cache-stats");
        let image_dir = root.join("image-previews");
        let thumbnail_dir = root.join("video-thumbnails");
        fs::create_dir_all(&image_dir).expect("image cache dir");
        fs::create_dir_all(&thumbnail_dir).expect("thumbnail cache dir");
        fs::write(image_dir.join("preview.png"), [1_u8; 3]).expect("preview file");
        fs::write(thumbnail_dir.join("thumb.jpg"), [2_u8; 5]).expect("thumbnail file");

        let stats = media_cache_stats_for_root(&root);

        let _ = fs::remove_dir_all(&root);
        assert_eq!(stats.image_preview_bytes, 3);
        assert_eq!(stats.video_thumbnail_bytes, 5);
        assert_eq!(stats.total_bytes, 8);
        assert_eq!(stats.file_count, 2);
    }

    #[test]
    fn prune_media_cache_removes_oldest_files_until_under_budget() {
        let root = unique_temp_dir("media-cache-prune");
        let image_dir = root.join("image-previews");
        fs::create_dir_all(&image_dir).expect("image cache dir");
        let first = image_dir.join("first.png");
        let second = image_dir.join("second.png");
        fs::write(&first, [1_u8; 8]).expect("first cache file");
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&second, [2_u8; 8]).expect("second cache file");

        prune_media_cache(&root, 8, MEDIA_CACHE_MAX_AGE_SECS).expect("prune cache");

        assert!(!first.exists());
        assert!(second.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn crop_pixels_accounts_for_cover_crop_from_resized_frame() {
        let result = crop_pixels(&crop(0.0, 0.0, 1.0, 1.0, 1280.0, 960.0), 1920, 1080);

        assert_eq!(result, (240, 0, 1440, 1080));
    }

    #[test]
    fn crop_pixels_applies_explicit_crop_inside_cover_crop() {
        let result = crop_pixels(
            &crop(120.0 / 1280.0, 0.0, 1160.0 / 1280.0, 1.0, 1280.0, 960.0),
            1920,
            1080,
        );

        assert_eq!(result, (375, 0, 1305, 1080));
    }

    #[test]
    fn image_screenshot_export_matches_system_crop_pixels() {
        if !command_available("magick")
            || !command_available("ffmpeg")
            || !command_available("ffprobe")
        {
            eprintln!(
                "skipping pixel crop export test because magick, ffmpeg, or ffprobe is missing"
            );
            return;
        }

        let test_id = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock should be after Unix epoch")
            .as_nanos();
        let temp_dir = std::env::temp_dir()
            .join(format!("sigma-crop-export-{}-{test_id}", std::process::id()));
        fs::create_dir_all(&temp_dir).expect("failed to create temp test directory");

        let source_path = temp_dir.join("source.png");
        let reference_path = temp_dir.join("reference.png");
        let output_dir = temp_dir.join("exported");
        fs::create_dir_all(&output_dir).expect("failed to create output directory");

        let generate = Command::new("magick")
            .args([
                "-size",
                "192x108",
                "xc:black",
                "-channel",
                "R",
                "-fx",
                "i/w",
                "-channel",
                "G",
                "-fx",
                "j/h",
                "-channel",
                "B",
                "-fx",
                "(i+j)/(w+h)",
                "+channel",
                "-depth",
                "8",
                source_path.to_str().expect("source path should be UTF-8"),
            ])
            .output()
            .expect("failed to run ImageMagick source generation");
        assert!(
            generate.status.success(),
            "ImageMagick source generation failed: {}",
            String::from_utf8_lossy(&generate.stderr)
        );

        let crop = crop(24.0 / 128.0, 18.0 / 72.0, 80.0 / 128.0, 42.0 / 72.0, 128.0, 72.0);
        let (crop_x, crop_y, crop_width, crop_height) = crop_pixels(&crop, 192, 108);
        let crop_geometry = format!("{crop_width}x{crop_height}+{crop_x}+{crop_y}");

        let reference = Command::new("magick")
            .args([
                source_path.to_str().expect("source path should be UTF-8"),
                "-crop",
                &crop_geometry,
                "+repage",
                "-depth",
                "8",
                reference_path.to_str().expect("reference path should be UTF-8"),
            ])
            .output()
            .expect("failed to run ImageMagick reference crop");
        assert!(
            reference.status.success(),
            "ImageMagick reference crop failed: {}",
            String::from_utf8_lossy(&reference.stderr)
        );

        let exported_path = save_media_screenshot_blocking(
            source_path.to_string_lossy().into_owned(),
            "image".to_string(),
            Some(output_dir.to_string_lossy().into_owned()),
            None,
            crop,
        )
        .expect("Sigma screenshot export should succeed");

        let compare = Command::new("magick")
            .args([
                "compare",
                "-metric",
                "AE",
                &exported_path,
                reference_path.to_str().expect("reference path should be UTF-8"),
                "null:",
            ])
            .output()
            .expect("failed to compare exported crop to reference crop");
        let stderr = String::from_utf8_lossy(&compare.stderr);
        let stdout = String::from_utf8_lossy(&compare.stdout);
        let compare_metric = stderr
            .split_whitespace()
            .next()
            .or_else(|| stdout.split_whitespace().next())
            .unwrap_or("");
        let differing_pixels = if compare.status.success() && compare_metric.is_empty() {
            0
        } else {
            compare_metric.parse::<u64>().unwrap_or(u64::MAX)
        };

        let _ = fs::remove_dir_all(&temp_dir);

        assert_eq!(
            differing_pixels, 0,
            "exported screenshot pixels differed from ImageMagick crop: stdout={stdout:?} stderr={stderr:?}"
        );
    }

    #[test]
    fn media_metadata_serializes_frame_rate_for_the_frontend_contract() {
        let value = serde_json::to_value(MediaMetadata {
            width: 1920,
            height: 1080,
            duration: 8.0,
            frame_rate: 23.976,
            size: 42,
        })
        .expect("serialize metadata");
        assert_eq!(value["frameRate"], serde_json::json!(23.976));
        assert!(value.get("frame_rate").is_none(), "snake_case leaked into IPC: {value}");
    }

    #[test]
    fn probe_media_rejects_unreadable_media_instead_of_inventing_dimensions() {
        if !command_available("ffprobe") {
            eprintln!("skipping: ffprobe unavailable");
            return;
        }
        let root = unique_temp_dir("probe-unreadable");
        fs::create_dir_all(&root).expect("temp dir");
        let garbage = root.join("not-a-video.mp4");
        fs::write(&garbage, b"definitely not an mp4").expect("garbage file");
        let result = probe_media_blocking(garbage.to_string_lossy().into_owned());
        let _ = fs::remove_dir_all(&root);
        let error = match result {
            Ok(_) => panic!("garbage media must not produce fallback metadata"),
            Err(error) => error,
        };
        assert!(error.contains("not-a-video.mp4"), "{error}");
        assert!(
            !error.contains(root.to_string_lossy().as_ref()),
            "error leaks absolute path: {error}"
        );
    }

    #[test]
    fn sub_second_video_still_gets_a_thumbnail() {
        if !command_available("ffmpeg") {
            eprintln!("skipping: ffmpeg unavailable");
            return;
        }
        let root = unique_temp_dir("short-thumbnail");
        fs::create_dir_all(&root).expect("temp dir");
        let clip = root.join("short.mp4");
        let generated = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=size=64x64:rate=15"])
            .args(["-t", "0.5", "-c:v", "mpeg4"])
            .arg(&clip)
            .status()
            .expect("run ffmpeg");
        assert!(generated.success(), "could not generate sub-second clip");
        let cache = root.join("cache");
        let mut context = tauri::test::mock_context(tauri::test::noop_assets());
        // Keep mock preview writes inside this test's temporary fixture.
        context.config_mut().identifier = cache.to_str().expect("UTF-8 fixture path").to_owned();
        let app = tauri::test::mock_builder().build(context).expect("mock app");
        assert_eq!(app.path().app_cache_dir().expect("cache directory"), cache);
        let thumbnail = generate_video_thumbnail_blocking(
            app.handle().clone(),
            clip.to_string_lossy().into_owned(),
        )
        .expect("thumbnail command");
        let thumbnail = thumbnail.expect("sub-second clips must fall back to their first frame");
        let size = fs::metadata(&thumbnail).map(|metadata| metadata.len()).unwrap_or(0);
        let _ = fs::remove_file(&thumbnail);
        let _ = fs::remove_dir_all(&root);
        assert!(size > 0, "thumbnail {thumbnail} is empty");
    }
}
