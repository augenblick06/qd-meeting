'use client';

import { useState, useEffect } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { open as openDialog } from '@tauri-apps/plugin-dialog';
import { listen } from '@tauri-apps/api/event';
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { Button } from '@/components/ui/button';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Progress } from '@/components/ui/progress';
import { FileAudio, Upload, X, CheckCircle, XCircle, Loader2 } from 'lucide-react';
import { toast } from 'sonner';

interface FileImportProgress {
  file_name: string;
  file_index: number;
  total_files: number;
  progress_percent: number;
  current_chunk: number;
  total_chunks: number;
  status: 'Starting' | 'ExtractingAudio' | 'Decoding' | 'Transcribing' | 'SavingToBackend' | 'Completed' | { Failed: { error: string } };
}

interface ImportResult {
  meeting_id: string;
  file_name: string;
  success: boolean;
  error: string | null;
  duration_seconds: number;
}

interface FileImportDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onImportComplete?: () => void;
}

const WHISPER_MODELS = [
  { value: 'tiny', label: 'Tiny (Fast, Basic Quality)' },
  { value: 'base', label: 'Base (Balanced)' },
  { value: 'small', label: 'Small (Good Quality)' },
  { value: 'medium', label: 'Medium (High Quality)' },
  { value: 'large-v3-turbo', label: 'Large V3 Turbo (Best Quality, Fast)' },
  { value: 'large-v3', label: 'Large V3 (Best Quality)' },
];

export function FileImportDialog({ open, onOpenChange, onImportComplete }: FileImportDialogProps) {
  const [selectedFiles, setSelectedFiles] = useState<string[]>([]);
  const [selectedModel, setSelectedModel] = useState('base');
  const [isImporting, setIsImporting] = useState(false);
  const [progress, setProgress] = useState<FileImportProgress | null>(null);
  const [results, setResults] = useState<ImportResult[]>([]);
  const [isDragOver, setIsDragOver] = useState(false);

  // Listen for import progress events
  useEffect(() => {
    if (!open) return;

    const unlisten = listen<FileImportProgress>('file-import-progress', (event) => {
      setProgress(event.payload);
    });

    return () => {
      unlisten.then(fn => fn());
    };
  }, [open]);

  const handleSelectFiles = async () => {
    try {
      const selected = await openDialog({
        multiple: true,
        filters: [{
          name: 'Audio/Video Files',
          extensions: ['mp3', 'mp4', 'wav', 'm4a', 'aac', 'flac', 'ogg', 'webm', 'mov', 'avi', 'mkv']
        }]
      });

      if (selected && Array.isArray(selected)) {
        setSelectedFiles(selected);
      } else if (selected) {
        setSelectedFiles([selected as string]);
      }
    } catch (error) {
      console.error('File selection error:', error);
      toast.error('Failed to select files');
    }
  };

  const handleDrop = async (e: React.DragEvent) => {
    e.preventDefault();
    setIsDragOver(false);

    // Note: Tauri doesn't support direct file drops yet
    // We'll still use the file picker
    toast.info('Please use the "Select Files" button to choose files');
  };

  const handleDragOver = (e: React.DragEvent) => {
    e.preventDefault();
    setIsDragOver(true);
  };

  const handleDragLeave = () => {
    setIsDragOver(false);
  };

  const handleStartImport = async () => {
    if (selectedFiles.length === 0) {
      toast.error('Please select files to import');
      return;
    }

    setIsImporting(true);
    setProgress(null);
    setResults([]);

    try {
      const importResults = await invoke<ImportResult[]>('import_audio_files', {
        filePaths: selectedFiles,
        modelName: selectedModel,
      });

      setResults(importResults);

      const successCount = importResults.filter(r => r.success).length;
      const failCount = importResults.filter(r => !r.success).length;

      if (successCount > 0) {
        toast.success(`Successfully imported ${successCount} file(s)`);
        onImportComplete?.();
      }

      if (failCount > 0) {
        toast.error(`Failed to import ${failCount} file(s)`);
      }

    } catch (error) {
      console.error('Import error:', error);
      toast.error(`Import failed: ${error}`);
    } finally {
      setIsImporting(false);
    }
  };

  const handleClose = () => {
    if (!isImporting) {
      setSelectedFiles([]);
      setProgress(null);
      setResults([]);
      onOpenChange(false);
    }
  };

  const getStatusText = (status: FileImportProgress['status']) => {
    if (typeof status === 'object' && 'Failed' in status) {
      return 'Failed';
    }
    switch (status) {
      case 'Starting': return 'Starting...';
      case 'ExtractingAudio': return 'Extracting audio from video...';
      case 'Decoding': return 'Decoding audio file...';
      case 'Transcribing': return 'Transcribing...';
      case 'SavingToBackend': return 'Saving...';
      case 'Completed': return 'Completed';
      default: return 'Processing...';
    }
  };

  return (
    <Dialog open={open} onOpenChange={handleClose}>
      <DialogContent className="sm:max-w-[600px]">
        <DialogHeader>
          <DialogTitle>Import Audio/Video Files</DialogTitle>
          <DialogDescription>
            Import MP3, MP4, WAV, and other audio/video files for transcription
          </DialogDescription>
        </DialogHeader>

        <div className="space-y-4">
          {/* File Selection */}
          {!isImporting && results.length === 0 && (
            <>
              <div
                className={`border-2 border-dashed rounded-lg p-8 text-center transition-colors ${
                  isDragOver ? 'border-blue-500 bg-blue-50' : 'border-gray-300'
                }`}
                onDrop={handleDrop}
                onDragOver={handleDragOver}
                onDragLeave={handleDragLeave}
              >
                <FileAudio className="mx-auto h-12 w-12 text-gray-400 mb-4" />
                <p className="text-sm text-gray-600 mb-2">
                  Drop files here or click to select
                </p>
                <Button onClick={handleSelectFiles} variant="outline" size="sm">
                  <Upload className="mr-2 h-4 w-4" />
                  Select Files
                </Button>
              </div>

              {/* Selected Files List */}
              {selectedFiles.length > 0 && (
                <div className="space-y-2">
                  <p className="text-sm font-medium">Selected Files ({selectedFiles.length}):</p>
                  <div className="max-h-32 overflow-y-auto space-y-1">
                    {selectedFiles.map((file, index) => (
                      <div key={index} className="flex items-center justify-between text-sm bg-gray-50 p-2 rounded">
                        <span className="truncate flex-1">{file.split('/').pop() || file.split('\\').pop()}</span>
                        <button
                          onClick={() => setSelectedFiles(files => files.filter((_, i) => i !== index))}
                          className="ml-2 text-gray-500 hover:text-red-600"
                        >
                          <X className="h-4 w-4" />
                        </button>
                      </div>
                    ))}
                  </div>
                </div>
              )}

              {/* Model Selection */}
              <div className="space-y-2">
                <label className="text-sm font-medium">Transcription Model:</label>
                <Select value={selectedModel} onValueChange={setSelectedModel}>
                  <SelectTrigger>
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    {WHISPER_MODELS.map(model => (
                      <SelectItem key={model.value} value={model.value}>
                        {model.label}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
                <p className="text-xs text-gray-500">
                  Larger models provide better accuracy but take longer to process
                </p>
              </div>

              {/* Action Buttons */}
              <div className="flex justify-end space-x-2">
                <Button variant="outline" onClick={handleClose}>
                  Cancel
                </Button>
                <Button
                  onClick={handleStartImport}
                  disabled={selectedFiles.length === 0}
                >
                  <Upload className="mr-2 h-4 w-4" />
                  Start Import
                </Button>
              </div>
            </>
          )}

          {/* Import Progress */}
          {isImporting && progress && (
            <div className="space-y-4">
              <div className="space-y-2">
                <div className="flex justify-between text-sm">
                  <span className="font-medium">{progress.file_name}</span>
                  <span className="text-gray-500">
                    {progress.file_index + 1} / {progress.total_files}
                  </span>
                </div>
                <Progress value={progress.progress_percent} className="h-2" />
                <div className="flex justify-between text-xs text-gray-500">
                  <span>{getStatusText(progress.status)}</span>
                  {progress.total_chunks > 0 && (
                    <span>
                      Chunk {progress.current_chunk} / {progress.total_chunks}
                    </span>
                  )}
                </div>
              </div>
            </div>
          )}

          {/* Results Summary */}
          {results.length > 0 && !isImporting && (
            <div className="space-y-2">
              <p className="text-sm font-medium">Import Results:</p>
              <div className="max-h-64 overflow-y-auto space-y-2">
                {results.map((result, index) => (
                  <div
                    key={index}
                    className={`flex items-center justify-between p-3 rounded border ${
                      result.success
                        ? 'bg-green-50 border-green-200'
                        : 'bg-red-50 border-red-200'
                    }`}
                  >
                    <div className="flex items-center space-x-2 flex-1">
                      {result.success ? (
                        <CheckCircle className="h-4 w-4 text-green-600" />
                      ) : (
                        <XCircle className="h-4 w-4 text-red-600" />
                      )}
                      <span className="text-sm truncate">{result.file_name}</span>
                    </div>
                    {result.success && (
                      <span className="text-xs text-gray-500">
                        {result.duration_seconds.toFixed(1)}s
                      </span>
                    )}
                    {result.error && (
                      <span className="text-xs text-red-600 truncate max-w-[200px]">
                        {result.error}
                      </span>
                    )}
                  </div>
                ))}
              </div>
              <div className="flex justify-end">
                <Button onClick={handleClose}>Done</Button>
              </div>
            </div>
          )}

          {/* Loading State */}
          {isImporting && !progress && (
            <div className="flex flex-col items-center justify-center py-8 space-y-4">
              <Loader2 className="h-8 w-8 animate-spin text-blue-600" />
              <p className="text-sm text-gray-600">Initializing import...</p>
            </div>
          )}
        </div>
      </DialogContent>
    </Dialog>
  );
}
