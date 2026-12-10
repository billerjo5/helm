-- Perceptual video quality metrics (VMAF NEG, CAMBI, SSIM, SSIMULACRA2)

ALTER TABLE jobs ADD COLUMN quality_metrics_json TEXT;
ALTER TABLE media_files ADD COLUMN staged_quality_metrics_json TEXT;
