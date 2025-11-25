// Audio file import module
// Supports MP3, MP4, AAC, FLAC, WAV, and more via symphonia
// Extracts audio from video files (MP4, etc.) using FFmpeg

use anyhow::{Result, anyhow};
use log::{info, warn, error, debug};
use std::path::{Path, PathBuf};
use std::fs::File;
use std::io::BufReader;
use symphonia::core::audio::{AudioBuffer, SampleBuffer, SignalSpec};
use symphonia::core::codecs::{DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use rubato::{
    Resampler, SincFixedIn, SincInterpolationParameters, SincInterpolationType, WindowFunction,
};
use serde::{Serialize, Deserialize};
use tauri::{AppHandle, Manager, Runtime};
use uuid::Uuid;

use crate::whisper_engine::WhisperEngine;
use super::audio_processing::create_meeting_folder;

/// Progress event emitted during file import
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileImportProgress {
    pub file_name: String,
    pub file_index: usize,
    pub total_files: usize,
    pub progress_percent: f32,
    pub current_chunk: usize,
    pub total_chunks: usize,
    pub status: ImportStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ImportStatus {
    Starting,
    ExtractingAudio,
    Decoding,
    Transcribing,
    SavingToBackend,
    Completed,
    Failed { error: String },
}

/// Result of importing a single file
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportResult {
    pub meeting_id: String,
    pub file_name: String,
    pub success: bool,
    pub error: Option<String>,
    pub duration_seconds: f32,
}

/// Audio file importer
pub struct AudioFileImporter {
    whisper_engine: WhisperEngine,
    backend_url: String,
}

impl AudioFileImporter {
    pub fn new(whisper_engine: WhisperEngine, backend_url: Option<String>) -> Self {
        Self {
            whisper_engine,
            backend_url: backend_url.unwrap_or_else(|| "http://localhost:5167".to_string()),
        }
    }

    /// Check if a file is a video format (requires audio extraction)
    fn is_video_file(path: &Path) -> bool {
        if let Some(ext) = path.extension() {
            let ext_lower = ext.to_string_lossy().to_lowercase();
            matches!(ext_lower.as_str(), "mp4" | "mov" | "avi" | "mkv" | "webm" | "flv")
        } else {
            false
        }
    }

    /// Extract audio from video file using FFmpeg
    async fn extract_audio_from_video(&self, video_path: &Path, output_path: &Path) -> Result<()> {
        use ffmpeg_sidecar::command::FfmpegCommand;
        use ffmpeg_sidecar::download::auto_download;

        info!("Extracting audio from video: {}", video_path.display());

        // Ensure FFmpeg is available
        auto_download().map_err(|e| anyhow!("Failed to ensure FFmpeg is available: {}", e))?;

        // Extract audio: Convert to 48kHz mono WAV (high quality intermediate format)
        // -vn: No video
        // -acodec pcm_s16le: 16-bit PCM (uncompressed, high quality)
        // -ar 48000: 48kHz sample rate
        // -ac 1: Mono (1 channel)
        let output = FfmpegCommand::new()
            .input(video_path.to_string_lossy().as_ref())
            .args(&["-vn", "-acodec", "pcm_s16le", "-ar", "48000", "-ac", "1"])
            .overwrite()
            .output(output_path.to_string_lossy().as_ref())
            .spawn()
            .map_err(|e| anyhow!("Failed to spawn FFmpeg: {}", e))?
            .wait()
            .map_err(|e| anyhow!("FFmpeg extraction failed: {}", e))?;

        if !output.success() {
            return Err(anyhow!("FFmpeg failed with exit code: {:?}", output.code()));
        }

        info!("Successfully extracted audio to: {}", output_path.display());
        Ok(())
    }

    /// Decode audio file to 16kHz mono float32 samples using symphonia
    /// Supports: MP3, MP4, AAC, FLAC, WAV, OGG, and more (auto-detected)
    fn decode_audio_file(&self, file_path: &Path) -> Result<(Vec<f32>, u32)> {
        info!("Decoding audio file: {}", file_path.display());

        // Open the file
        let file = File::open(file_path)
            .map_err(|e| anyhow!("Failed to open audio file: {}", e))?;
        let mss = MediaSourceStream::new(Box::new(BufReader::new(file)), Default::default());

        // Create a hint based on file extension
        let mut hint = Hint::new();
        if let Some(ext) = file_path.extension() {
            hint.with_extension(&ext.to_string_lossy());
        }

        // Probe the file to get format reader
        let probed = symphonia::default::get_probe()
            .format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default())
            .map_err(|e| anyhow!("Failed to probe audio file: {}", e))?;

        let mut format = probed.format;
        let track = format
            .default_track()
            .ok_or_else(|| anyhow!("No audio track found in file"))?;

        let track_id = track.id;
        let codec_params = track.codec_params.clone();
        let original_sample_rate = codec_params.sample_rate.unwrap_or(48000);
        let original_channels = codec_params.channels.map(|c| c.count()).unwrap_or(1);

        info!("Audio format: {} Hz, {} channels", original_sample_rate, original_channels);

        // Create decoder
        let mut decoder = symphonia::default::get_codecs()
            .make(&codec_params, &DecoderOptions::default())
            .map_err(|e| anyhow!("Failed to create audio decoder: {}", e))?;

        // Decode all audio packets
        let mut all_samples: Vec<f32> = Vec::new();
        let mut sample_buf = None;

        loop {
            let packet = match format.next_packet() {
                Ok(packet) => packet,
                Err(symphonia::core::errors::Error::IoError(e))
                    if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    debug!("Reached end of audio file");
                    break;
                }
                Err(e) => {
                    // Skip decoding errors for corrupt packets, continue processing
                    warn!("Error reading packet (skipping): {}", e);
                    continue;
                }
            };

            // Skip non-audio packets
            if packet.track_id() != track_id {
                continue;
            }

            // Decode packet
            match decoder.decode(&packet) {
                Ok(decoded) => {
                    // Initialize sample buffer on first packet
                    if sample_buf.is_none() {
                        let spec = *decoded.spec();
                        let duration = decoded.capacity() as u64;
                        sample_buf = Some(SampleBuffer::<f32>::new(duration, spec));
                    }

                    // Copy decoded audio to sample buffer
                    if let Some(ref mut buf) = sample_buf {
                        buf.copy_interleaved_ref(decoded);

                        // Collect all samples
                        all_samples.extend_from_slice(buf.samples());
                    }
                }
                Err(e) => {
                    // Skip corrupted packets, continue processing
                    warn!("Error decoding packet (skipping): {}", e);
                    continue;
                }
            }
        }

        if all_samples.is_empty() {
            return Err(anyhow!("No audio data decoded from file"));
        }

        info!("Decoded {} samples at {} Hz", all_samples.len(), original_sample_rate);

        // Convert to mono if stereo/multi-channel (simple average downmix)
        let mono_samples = if original_channels > 1 {
            info!("Converting {} channels to mono", original_channels);
            let mut mono = Vec::with_capacity(all_samples.len() / original_channels);
            for chunk in all_samples.chunks_exact(original_channels) {
                let sum: f32 = chunk.iter().sum();
                mono.push(sum / original_channels as f32);
            }
            mono
        } else {
            all_samples
        };

        // Resample to 16kHz (Whisper's expected rate)
        let resampled = if original_sample_rate != 16000 {
            info!("Resampling from {} Hz to 16000 Hz", original_sample_rate);
            self.resample_audio(&mono_samples, original_sample_rate, 16000)?
        } else {
            mono_samples
        };

        info!("Final audio: {} samples at 16kHz mono", resampled.len());
        Ok((resampled, 16000))
    }

    /// Resample audio using high-quality sinc resampler
    fn resample_audio(&self, samples: &[f32], from_rate: u32, to_rate: u32) -> Result<Vec<f32>> {
        if from_rate == to_rate {
            return Ok(samples.to_vec());
        }

        // Calculate chunk size for processing
        let chunk_size = from_rate as usize; // 1 second chunks

        // Create high-quality sinc resampler
        let params = SincInterpolationParameters {
            sinc_len: 256,
            f_cutoff: 0.95,
            interpolation: SincInterpolationType::Linear,
            oversampling_factor: 256,
            window: WindowFunction::BlackmanHarris2,
        };

        let mut resampler = SincFixedIn::<f32>::new(
            to_rate as f64 / from_rate as f64,
            2.0,
            params,
            chunk_size,
            1, // 1 channel (mono)
        ).map_err(|e| anyhow!("Failed to create resampler: {}", e))?;

        let mut resampled = Vec::new();
        let mut input_chunks: Vec<Vec<f32>> = samples
            .chunks(chunk_size)
            .map(|chunk| chunk.to_vec())
            .collect();

        // Pad last chunk if needed
        if let Some(last_chunk) = input_chunks.last_mut() {
            if last_chunk.len() < chunk_size {
                last_chunk.resize(chunk_size, 0.0);
            }
        }

        // Process all chunks
        for chunk in input_chunks {
            let input = vec![chunk]; // Wrap in vec for 1-channel input
            let output = resampler.process(&input, None)
                .map_err(|e| anyhow!("Resampling failed: {}", e))?;

            if let Some(channel_data) = output.first() {
                resampled.extend_from_slice(channel_data);
            }
        }

        Ok(resampled)
    }

    /// Import and transcribe a single audio file
    pub async fn import_file<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        file_path: &Path,
        model_name: &str,
        file_index: usize,
        total_files: usize,
        recordings_folder: &Path,
    ) -> Result<ImportResult> {
        let file_name = file_path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();

        info!("Starting import for file: {} ({}/{})", file_name, file_index + 1, total_files);

        // Emit starting event
        let _ = app.emit("file-import-progress", FileImportProgress {
            file_name: file_name.clone(),
            file_index,
            total_files,
            progress_percent: 0.0,
            current_chunk: 0,
            total_chunks: 0,
            status: ImportStatus::Starting,
        });

        // Generate meeting ID
        let meeting_id = Uuid::new_v4().to_string();

        // Create meeting folder
        let meeting_name = file_path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();

        let meeting_folder = create_meeting_folder(
            &recordings_folder.to_path_buf(),
            &meeting_name
        )?;

        // Handle video files: extract audio first
        let audio_path = if Self::is_video_file(file_path) {
            let _ = app.emit("file-import-progress", FileImportProgress {
                file_name: file_name.clone(),
                file_index,
                total_files,
                progress_percent: 5.0,
                current_chunk: 0,
                total_chunks: 0,
                status: ImportStatus::ExtractingAudio,
            });

            let extracted_path = meeting_folder.join("extracted_audio.wav");
            self.extract_audio_from_video(file_path, &extracted_path).await?;
            extracted_path
        } else {
            file_path.to_path_buf()
        };

        // Decode audio file
        let _ = app.emit("file-import-progress", FileImportProgress {
            file_name: file_name.clone(),
            file_index,
            total_files,
            progress_percent: 10.0,
            current_chunk: 0,
            total_chunks: 0,
            status: ImportStatus::Decoding,
        });

        let (audio_samples, sample_rate) = self.decode_audio_file(&audio_path)?;
        let duration_seconds = audio_samples.len() as f32 / sample_rate as f32;

        info!("Audio duration: {:.2} seconds", duration_seconds);

        // Load Whisper model
        self.whisper_engine.load_model(model_name).await?;

        // Split into 30-second chunks for transcription
        let chunk_duration_seconds = 30.0;
        let chunk_size = (sample_rate as f32 * chunk_duration_seconds) as usize;
        let chunks: Vec<&[f32]> = audio_samples.chunks(chunk_size).collect();
        let total_chunks = chunks.len();

        info!("Processing {} chunks of {} seconds each", total_chunks, chunk_duration_seconds);

        // Transcribe each chunk
        let mut all_transcripts = Vec::new();

        for (chunk_index, chunk) in chunks.iter().enumerate() {
            let progress_percent = 10.0 + (80.0 * (chunk_index as f32 / total_chunks as f32));

            let _ = app.emit("file-import-progress", FileImportProgress {
                file_name: file_name.clone(),
                file_index,
                total_files,
                progress_percent,
                current_chunk: chunk_index + 1,
                total_chunks,
                status: ImportStatus::Transcribing,
            });

            // Transcribe chunk
            let (text, _confidence, _is_empty) = self.whisper_engine
                .transcribe_audio_with_confidence(chunk.to_vec(), None)
                .await?;

            if !text.trim().is_empty() {
                let audio_start_time = chunk_index as f32 * chunk_duration_seconds;
                let audio_end_time = audio_start_time + (chunk.len() as f32 / sample_rate as f32);
                let duration = audio_end_time - audio_start_time;

                // Format timestamp for display
                let minutes = (audio_start_time / 60.0) as u32;
                let seconds = (audio_start_time % 60.0) as u32;
                let timestamp = format!("[{:02}:{:02}]", minutes, seconds);

                all_transcripts.push(serde_json::json!({
                    "id": format!("{}-{}", meeting_id, chunk_index),
                    "text": text.trim(),
                    "timestamp": timestamp,
                    "audio_start_time": audio_start_time,
                    "audio_end_time": audio_end_time,
                    "duration": duration,
                }));

                debug!("Chunk {}/{}: {}", chunk_index + 1, total_chunks, text.trim());
            }
        }

        // Save to backend
        let _ = app.emit("file-import-progress", FileImportProgress {
            file_name: file_name.clone(),
            file_index,
            total_files,
            progress_percent: 95.0,
            current_chunk: total_chunks,
            total_chunks,
            status: ImportStatus::SavingToBackend,
        });

        self.save_to_backend(
            &meeting_id,
            &meeting_name,
            &all_transcripts,
            &meeting_folder,
            file_path,
        ).await?;

        // Emit completed event
        let _ = app.emit("file-import-progress", FileImportProgress {
            file_name: file_name.clone(),
            file_index,
            total_files,
            progress_percent: 100.0,
            current_chunk: total_chunks,
            total_chunks,
            status: ImportStatus::Completed,
        });

        info!("Successfully imported file: {}", file_name);

        Ok(ImportResult {
            meeting_id,
            file_name,
            success: true,
            error: None,
            duration_seconds,
        })
    }

    /// Save meeting and transcripts to backend
    async fn save_to_backend(
        &self,
        meeting_id: &str,
        meeting_name: &str,
        transcripts: &[serde_json::Value],
        meeting_folder: &Path,
        original_file_path: &Path,
    ) -> Result<()> {
        let client = reqwest::Client::new();

        // Save meeting record
        let meeting_data = serde_json::json!({
            "meeting_title": meeting_name,
            "transcripts": transcripts,
            "folder_path": meeting_folder.to_string_lossy(),
        });

        let response = client
            .post(format!("{}/save-transcript", self.backend_url))
            .json(&meeting_data)
            .send()
            .await
            .map_err(|e| anyhow!("Failed to save meeting: {}", e))?;

        if !response.status().is_success() {
            return Err(anyhow!("Backend returned error: {}", response.status()));
        }

        // Get the response to extract meeting_id
        let save_response: serde_json::Value = response.json().await
            .map_err(|e| anyhow!("Failed to parse backend response: {}", e))?;

        let backend_meeting_id = save_response["meeting_id"]
            .as_str()
            .ok_or_else(|| anyhow!("Backend did not return meeting_id"))?;

        info!("Saved meeting to backend with ID: {}", backend_meeting_id);

        // Update meeting to mark as imported with original file path
        // We'll need a new backend endpoint for this, but for now we can work with existing
        // The backend migration already added source_type and original_file_path fields

        Ok(())
    }

    /// Import multiple files sequentially
    pub async fn import_files<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        file_paths: Vec<PathBuf>,
        model_name: String,
        recordings_folder: PathBuf,
    ) -> Vec<ImportResult> {
        let total_files = file_paths.len();
        let mut results = Vec::new();

        for (index, file_path) in file_paths.iter().enumerate() {
            match self.import_file(app, file_path, &model_name, index, total_files, &recordings_folder).await {
                Ok(result) => results.push(result),
                Err(e) => {
                    error!("Failed to import file {}: {}", file_path.display(), e);

                    let file_name = file_path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string();

                    // Emit failed event
                    let _ = app.emit("file-import-progress", FileImportProgress {
                        file_name: file_name.clone(),
                        file_index: index,
                        total_files,
                        progress_percent: 0.0,
                        current_chunk: 0,
                        total_chunks: 0,
                        status: ImportStatus::Failed {
                            error: e.to_string(),
                        },
                    });

                    results.push(ImportResult {
                        meeting_id: String::new(),
                        file_name,
                        success: false,
                        error: Some(e.to_string()),
                        duration_seconds: 0.0,
                    });
                }
            }
        }

        results
    }
}
