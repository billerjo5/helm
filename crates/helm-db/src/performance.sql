-- Half-open adjacent windows. Reset snapshots exclude jobs by timestamp and ID.
WITH config AS (
    SELECT value_json AS doc FROM settings WHERE key='library_stats_baselines'
), resets AS (
    SELECT NULL AS library, json_extract(doc,'$.global') AS rule FROM config
    UNION ALL SELECT j.key, j.value FROM config, json_each(doc,'$.byLibrary') AS j
), classified AS (
    SELECT *,
           CASE WHEN automation_item_id IS NULL THEN 'standard' ELSE 'automation' END AS source,
           CASE WHEN script_launched THEN 'recorded' ELSE 'unrecorded' END AS script
    FROM jobs WHERE stats_hidden = 0
), attempts AS (
    SELECT j.source, j.script, j.status, j.job_type, j.input_size_bytes, j.output_size_bytes, j.finished_at,
           COALESCE(j.finished_at,j.started_at) AS ts,
           CASE WHEN julianday(j.finished_at)>=julianday(j.started_at)
                THEN round((julianday(j.finished_at)-julianday(j.started_at))*86400,3) END AS elapsed,
           CASE ?7 WHEN 'node' THEN j.node_id WHEN 'library' THEN j.library_id
                WHEN 'source' THEN j.source WHEN 'script' THEN j.script
                WHEN 'outcome' THEN j.status WHEN 'workerSlot' THEN j.worker_slot
                WHEN 'week' THEN date(COALESCE(j.finished_at,j.started_at),'weekday 0','-6 days')
                WHEN 'month' THEN date(COALESCE(j.finished_at,j.started_at),'start of month')
                WHEN 'jobType' THEN j.job_type WHEN 'hour' THEN strftime('%Y-%m-%d %H:00',COALESCE(j.finished_at,j.started_at))
                ELSE date(COALESCE(j.finished_at,j.started_at)) END AS dimension
    FROM classified j
    WHERE (?10 = 'all' OR j.source = ?10)
        AND (?11 IS NULL OR j.script = ?11)
        AND status IN ('completed','staged','failed','cancelled')
        AND julianday(COALESCE(j.finished_at,j.started_at)) >= julianday(?1)
        AND julianday(COALESCE(j.finished_at,j.started_at)) < julianday(?3)
        AND (?4 IS NULL OR j.library_id=?4) AND (?5 IS NULL OR j.node_id=?5)
        AND (?6 IS NULL OR j.job_type=?6)
        AND NOT EXISTS (SELECT 1 FROM resets r WHERE (r.library IS NULL OR r.library=j.library_id)
            AND (julianday(COALESCE(j.finished_at,j.started_at)) < julianday(json_extract(r.rule,'$.resetAt'))
                OR j.id IN (SELECT value FROM json_each(r.rule,'$.excludedJobIds'))))
), expanded AS (
    SELECT *, julianday(ts)>=julianday(?2) AS kind, '' AS bucket FROM attempts
    UNION ALL
    SELECT *, 2, dimension FROM attempts WHERE julianday(ts)>=julianday(?2)
), ranked AS (
    SELECT *, row_number() OVER (PARTITION BY kind,bucket ORDER BY elapsed NULLS LAST) AS rn,
           count(elapsed) OVER (PARTITION BY kind,bucket) AS n
    FROM expanded
)
SELECT kind,bucket,unixepoch(bucket) AS bucket_start,
       unixepoch(bucket, CASE ?7 WHEN 'hour' THEN '+1 hour' WHEN 'week' THEN '+7 days'
                 WHEN 'month' THEN '+1 month' ELSE '+1 day' END) AS bucket_end,
       COALESCE(CASE ?7 WHEN 'node' THEN (SELECT name FROM nodes WHERE id=bucket)
                        WHEN 'library' THEN (SELECT name FROM libraries WHERE id=bucket) END,bucket) AS label,
       count(*) AS jobs, sum(job_type='transcode') AS transcode_jobs,
       sum(job_type='health_check') AS health_check_jobs, sum(source='standard') AS standard_jobs,
       sum(source='automation') AS automation_jobs, sum(script='recorded') AS script_jobs,
       sum(status IN ('completed','staged')) AS succeeded,
       sum(status='failed') AS failed, sum(status='cancelled') AS cancelled,
       sum(CASE WHEN status IN ('completed','staged') THEN input_size_bytes ELSE 0 END) AS input_bytes,
       sum(CASE WHEN status IN ('completed','staged') AND job_type='transcode'
                AND output_size_bytes>input_size_bytes THEN 1 ELSE 0 END) AS grew,
       avg(elapsed) AS mean_secs, max(elapsed) AS max_secs,
       avg(CASE WHEN rn IN ((n+1)/2,(n+2)/2) THEN elapsed END) AS median_secs,
       max(CASE WHEN rn=(95*n+99)/100 THEN elapsed END) AS p95_secs,
       max(finished_at) AS latest
FROM ranked GROUP BY kind,bucket
ORDER BY kind, CASE WHEN ?8 THEN bucket END DESC, jobs DESC, bucket LIMIT ?9
