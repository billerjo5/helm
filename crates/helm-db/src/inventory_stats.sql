-- Keep probe documents in SQLite. Missing measurements remain null.
WITH files AS (
 SELECT id,library_id,video_codec,video_height,video_width,container,status,health_status,duration_secs,bitrate_bps,
        CASE WHEN json_valid(probe_json) THEN probe_json ELSE '{}' END AS probe
 FROM media_files WHERE ?1 IS NULL OR library_id=?1
), streams AS (
 SELECT f.id, j.value->>'$.codec_type' AS kind, j.value->>'$.codec_name' AS codec,
        lower(COALESCE(nullif(j.value->>'$.tags.language',''),'und')) AS lang,
        CASE WHEN (j.value->>'$.nb_frames') GLOB '[0-9]*' THEN CAST(j.value->>'$.nb_frames' AS REAL) END AS frames
 FROM files f,json_each(f.probe,'$.streams') j WHERE j.type='object'
), counts AS (
 SELECT id,count(*) AS n,sum(frames) AS frames FROM streams GROUP BY id
)
SELECT json_object(
 'files',count(*),'probed',count(c.n),'streams',coalesce(sum(c.n),0),
 'held',count(*) FILTER (WHERE status='hold'),
 'transcodeErrors',count(*) FILTER (WHERE status='error'),
 'healthErrors',count(*) FILTER (WHERE health_status IN ('corrupted','error')),
 'duration',json_object('average',avg(duration_secs),'maximum',max(duration_secs),'total',sum(duration_secs),'measured',count(duration_secs)),
 'bitrate',json_object('average',avg(bitrate_bps),'maximum',max(bitrate_bps),'total',sum(bitrate_bps),'measured',count(bitrate_bps)),
 'frames',json_object('average',avg(c.frames),'maximum',max(c.frames),'total',sum(c.frames),'measured',count(c.frames)),
 'languages',(SELECT json_group_array(json_object('name',lang,'count',num)) FROM
     (SELECT lang,count(*) num FROM streams WHERE kind IN ('audio','subtitle') GROUP BY lang ORDER BY num DESC LIMIT 200)),
 'audio',(SELECT json_group_array(json_object('name',codec,'count',num)) FROM
     (SELECT codec,count(*) num FROM streams WHERE kind='audio' GROUP BY codec ORDER BY num DESC LIMIT 100)),
 'streamsPerVideo',(SELECT json_group_array(json_object('name',n,'count',num)) FROM
     (SELECT n,count(*) num FROM counts JOIN files USING(id) WHERE video_codec IS NOT NULL GROUP BY n ORDER BY n LIMIT 200)),
 'codecs',(SELECT json_group_array(json_object('name',coalesce(nullif(lower(video_codec),''),'unknown'),'count',num)) FROM
     (SELECT coalesce(nullif(lower(video_codec),''),'unknown') AS video_codec,count(*) num FROM files GROUP BY 1 ORDER BY num DESC LIMIT 100)),
 'containers',(SELECT json_group_array(json_object('name',name,'count',num)) FROM
     (SELECT coalesce(nullif(lower(container),''),'unknown') AS name,count(*) num FROM files GROUP BY 1 ORDER BY num DESC LIMIT 100)),
 'resolutions',(SELECT json_group_array(json_object('name',name,'count',num)) FROM
     (SELECT CASE WHEN video_width IS NOT NULL AND video_height IS NOT NULL THEN video_width||'×'||video_height ELSE 'Unknown' END AS name,count(*) num FROM files GROUP BY name ORDER BY num DESC LIMIT 100)),
 'transcode',(SELECT json_group_array(json_object('name',status,'count',num)) FROM
     (SELECT status,count(*) num FROM files GROUP BY status ORDER BY num DESC)),
 'health',(SELECT json_group_array(json_object('name',health_status,'count',num)) FROM
     (SELECT health_status,count(*) num FROM files GROUP BY health_status ORDER BY num DESC))
) FROM files f LEFT JOIN counts c ON f.id=c.id
