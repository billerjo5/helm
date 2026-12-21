-- Structured library health-check policy and per-node thorough health-check options.

ALTER TABLE libraries ADD COLUMN health_check_policy_json TEXT;
ALTER TABLE nodes ADD COLUMN health_check_config_json TEXT;
