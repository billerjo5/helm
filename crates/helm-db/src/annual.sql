WITH cfg AS (
    SELECT value_json doc FROM settings WHERE key='library_stats_baselines'
), resets AS (
    SELECT NULL AS library,json_extract(doc,'$.global') AS rule FROM cfg
    UNION ALL SELECT j.key,j.value FROM cfg,json_each(doc,'$.byLibrary') j
), attempts AS (
    SELECT j.*,COALESCE(j.finished_at,j.started_at) AS ts,date(COALESCE(j.finished_at,j.started_at)) AS day,
           CASE WHEN julianday(j.finished_at)>=julianday(j.started_at)
                THEN round((julianday(j.finished_at)-julianday(j.started_at))*86400,3) END AS seconds
    FROM jobs j WHERE j.automation_item_id IS NULL AND j.stats_hidden=0
      AND COALESCE(j.finished_at,j.started_at)>=?1 AND COALESCE(j.finished_at,j.started_at)<?2
      AND j.status IN ('completed','staged','failed','cancelled')
      AND NOT EXISTS (SELECT 1 FROM resets r WHERE (r.library IS NULL OR r.library=j.library_id)
        AND (julianday(COALESCE(j.finished_at,j.started_at))<julianday(json_extract(r.rule,'$.resetAt'))
             OR j.id IN (SELECT value FROM json_each(r.rule,'$.excludedJobIds'))))
), events AS (
    SELECT library_id, node_id, removed_bytes-written_bytes AS delta FROM storage_changes s WHERE published_at>=?1 AND published_at<?2
      AND NOT EXISTS (SELECT 1 FROM resets r WHERE (r.library IS NULL OR r.library=s.library_id)
        AND (julianday(s.published_at)<julianday(json_extract(r.rule,'$.resetAt')) OR s.event_id IN (SELECT value FROM json_each(r.rule,'$.excludedEventIds'))))
)
SELECT json_object('jobs',count(*),'succeeded',count(*) FILTER(WHERE status IN ('completed','staged')),
 'failed',count(*) FILTER(WHERE status='failed'),'cancelled',count(*) FILTER(WHERE status='cancelled'),
 'transcodes',count(*) FILTER(WHERE job_type='transcode'),'checks',count(*) FILTER(WHERE job_type='health_check'),
 'totalSecs',coalesce(sum(seconds),0),'longestSecs',max(seconds),'activeDays',count(distinct day),
 'busiestDay',(SELECT day FROM attempts GROUP BY day ORDER BY count(*) DESC,day LIMIT 1),
 'busiestMonth',(SELECT substr(day,1,7) AS month FROM attempts GROUP BY month ORDER BY count(*) DESC,month LIMIT 1),
 'netBytes',(SELECT coalesce(sum(delta),0) FROM events),'biggestSaving',(SELECT max(delta) FROM events WHERE delta>0),
 'biggestGrowth',(SELECT -min(delta) FROM events WHERE delta<0),
 'nodes',(SELECT json_group_array(json_object('id',id,'name',label,'count',n,'succeeded',succ,'failed',fail,'savedBytes',saved)) FROM
            (SELECT node_id AS id,coalesce(nodes.name,node_id) AS label,count(*) AS n,
                    count(*) FILTER(WHERE a.status IN ('completed','staged')) AS succ,
                    count(*) FILTER(WHERE a.status='failed') AS fail,
                    coalesce((SELECT sum(e.delta) FROM events e WHERE e.node_id=a.node_id),0) AS saved
             FROM attempts a LEFT JOIN nodes ON nodes.id=a.node_id GROUP BY a.node_id ORDER BY n DESC,a.node_id LIMIT 20)),
 'libraries',(SELECT json_group_array(json_object('id',id,'name',label,'count',n,'succeeded',succ,'failed',fail,'savedBytes',saved)) FROM
            (SELECT library_id AS id,coalesce(libraries.name,library_id) AS label,count(*) AS n,
                    count(*) FILTER(WHERE a.status IN ('completed','staged')) AS succ,
                    count(*) FILTER(WHERE a.status='failed') AS fail,
                    coalesce((SELECT sum(e.delta) FROM events e WHERE e.library_id=a.library_id),0) AS saved
             FROM attempts a LEFT JOIN libraries ON libraries.id=a.library_id GROUP BY a.library_id ORDER BY n DESC,a.library_id LIMIT 20))
) FROM attempts
