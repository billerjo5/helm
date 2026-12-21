import { PerformancePanel } from '../components/PerformancePanel';
import {
  AnnualSummaryWidget,
  InventoryDistributionsWidget,
  LibraryEtaWidget,
  NodeLibraryMatrixWidget,
  RecentFailuresWidget,
  ResourceHistoryWidget,
  TargetCodecProgressWidget,
  WorkerHistoryWidget,
} from '../components/AnalyticsWidgets';
import { readFilters } from '../lib/performance';
import { DuplicateComparison } from '../components/DuplicateComparison';
import { useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  Area,
  AreaChart,
  Bar,
  BarChart,
  CartesianGrid,
  Cell,
  ResponsiveContainer,
  Tooltip,
  XAxis,
  YAxis,
} from 'recharts';
import {
  BarChart3,
  CheckCircle2,
  Copy,
  Download,
  HardDrive,
  Link2,
  RefreshCw,
  Server,
  Sparkles,
} from 'lucide-react';
import { helmApi } from '../api/helm';
import type { DuplicateGroup, Job } from '../types/helm';
import {
  Badge,
  Button,
  EmptyState,
  Panel,
  PanelHeader,
  Select,
  StatCard,
} from '../components/ui';
import { useToast } from '../components/Toast';
import { formatBytes } from '../lib/format';

const COLORS = ['#22d3ee', '#34d399', '#a78bfa', '#fbbf24', '#fb7185', '#60a5fa', '#94a3b8'];

export function AnalyticsPage({ onOpenJobLog }: { onOpenJobLog?: (job: Job) => void }) {
  const qc = useQueryClient();
  const { notify } = useToast();

  const [tab, setTab] = useState<'analytics' | 'performance' | 'inventory' | 'resources' | 'annual' | 'duplicates'>(() =>
    location.hash.startsWith('#performance?') ? 'performance' : 'analytics',
  );
  const [range, setRange] = useState<'7d' | '30d' | '90d' | 'all'>('30d');
  const [libraryId, setLibraryId] = useState(() => readFilters(location.hash).libraryId);
  const [comparison, setComparison] = useState<DuplicateGroup | null>(null);
  const [scanningMode, setScanningMode] = useState<'sampled' | 'full' | null>(null);

  const { data: libraries = [] } = useQuery({
    queryKey: ['libraries'],
    queryFn: helmApi.listLibraries,
  });

  const { data } = useQuery({
    queryKey: ['analytics', range, libraryId],
    queryFn: () => helmApi.analytics({ range, libraryId: libraryId || undefined }),
    enabled: tab === 'analytics',
    refetchInterval: 15000,
  });

  const { data: dupReport } = useQuery({
    queryKey: ['duplicates', libraryId],
    queryFn: () => helmApi.getDuplicates(libraryId || undefined),
    enabled: tab === 'duplicates',
    refetchInterval: 20000,
  });

  const handleDuplicateScan = async (mode: 'sampled' | 'full') => {
    setScanningMode(mode);
    try {
      const res = await helmApi.scanDuplicates({
        libraryId: libraryId || undefined,
        mode,
      });
      qc.setQueryData(['duplicates', libraryId], res.report);
      notify(
        'success',
        `Duplicate scan (${res.mode}) complete`,
        `Hashed ${res.hashedFiles}/${res.scannedFiles} file(s) · ${res.report.totalExactDuplicateGroups} exact duplicate group(s), ${res.report.totalHardlinkGroups} hardlink group(s)`,
      );
    } catch (e) {
      notify('error', 'Duplicate scan failed', e instanceof Error ? e.message : undefined);
    } finally {
      setScanningMode(null);
    }
  };

  const renderDuplicateGroupList = (
    groups: DuplicateGroup[],
    emptyText: string,
    badgeVariant: 'rose' | 'amber' | 'cyan',
  ) => {
    if (groups.length === 0) {
      return <div className="text-xs text-slate-500">{emptyText}</div>;
    }
    return (
      <div className="space-y-3">
        {groups.map((g) => (
          <div key={g.key} className="rounded-xl border border-slate-800 bg-inset p-3.5 space-y-2">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex flex-wrap items-center gap-2">
                <Badge variant={badgeVariant}>{g.kind.replace(/_/g, ' ')}</Badge>
                <span className="text-xs font-semibold text-slate-100">{g.label}</span>
              </div>
              {g.files.length >= 2 && (
                <Button variant="secondary" size="xs" onClick={() => setComparison(g)}>Compare files</Button>
              )}
              <Badge variant={g.reclaimableBytes > 0 ? 'amber' : 'neutral'}>
                {g.reclaimableBytes > 0
                  ? `Est. reclaimable: ${formatBytes(g.reclaimableBytes)}`
                  : g.kind === 'sampled_hash'
                    ? 'Candidate (run Full SHA-256 to verify)'
                    : g.kind === 'hardlink' ? 'Shared storage' : 'No estimated savings'}
              </Badge>
            </div>
            <div className="divide-y divide-slate-800/70">
              {g.files.map((f) => (
                <div
                  key={f.fileId}
                  className="py-1.5 flex flex-wrap items-center justify-between gap-2 text-[11.5px]"
                >
                  <div className="min-w-0">
                    <span className="font-mono text-slate-200 break-all">{f.absPath}</span>
                    <div className="text-[10.5px] text-slate-500 flex flex-wrap gap-2 mt-0.5">
                      <span>{f.libraryName}</span>
                      {f.videoCodec && <span>codec: {f.videoCodec}</span>}
                      {f.videoHeight && <span>{f.videoHeight}p</span>}
                      {f.inodeKey && <span className="font-mono">inode: {f.inodeKey}</span>}
                    </div>
                  </div>
                  <span className="font-mono text-xs text-slate-300 shrink-0">
                    {formatBytes(f.sizeBytes)}
                  </span>
                </div>
              ))}
            </div>
          </div>
        ))}
      </div>
    );
  };

  return (
    <div className="space-y-5">
      {comparison && <DuplicateComparison group={comparison} onClose={() => setComparison(null)} />}
      {/* Top Toolbar: Tabs + Range + Library + CSV Export */}
      <div className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-slate-800 bg-panel px-4 py-3">
        <div className="flex flex-wrap items-center gap-1.5">
          <Button
            variant={tab === 'analytics' ? 'primary' : 'ghost'}
            size="sm"
            onClick={() => setTab('analytics')}
          >
            <BarChart3 className="h-3.5 w-3.5" /> Historical Analytics
          </Button>
          <Button variant={tab === 'performance' ? 'primary' : 'ghost'} size="sm" onClick={() => setTab('performance')}>
            Job Performance
          </Button>
          <Button variant={tab === 'inventory' ? 'primary' : 'ghost'} size="sm" onClick={() => setTab('inventory')}>
            Inventory &amp; Matrix
          </Button>
          <Button variant={tab === 'resources' ? 'primary' : 'ghost'} size="sm" onClick={() => setTab('resources')}>
            Resources &amp; Workers
          </Button>
          <Button variant={tab === 'annual' ? 'primary' : 'ghost'} size="sm" onClick={() => setTab('annual')}>
            Annual Recap
          </Button>
          <Button
            variant={tab === 'duplicates' ? 'primary' : 'ghost'}
            size="sm"
            onClick={() => setTab('duplicates')}
          >
            <Copy className="h-3.5 w-3.5" /> Duplicate Media (Read-Only)
          </Button>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <Select
            aria-label="Library filter"
            value={libraryId}
            onChange={(e) => setLibraryId(e.target.value)}
            className="w-44"
          >
            <option value="">All Libraries</option>
            {libraryId && !libraries.some(l => l.id === libraryId) && <option value={libraryId}>{libraryId}</option>}
            {libraries.map((l) => (
              <option key={l.id} value={l.id}>
                {l.name}
              </option>
            ))}
          </Select>

          {tab === 'analytics' && (
            <>
              <div className="flex items-center rounded-lg border border-slate-800 bg-inset p-0.5">
                {(['7d', '30d', '90d', 'all'] as const).map((r) => (
                  <button
                    key={r}
                    type="button"
                    onClick={() => setRange(r)}
                    className={`rounded-md px-2.5 py-1 text-xs font-medium transition ${
                      range === r
                        ? 'bg-cyan-500/20 text-cyan-200'
                        : 'text-slate-400 hover:text-slate-200'
                    }`}
                  >
                    {r === 'all' ? 'All Time' : r.toUpperCase()}
                  </button>
                ))}
              </div>

              <a
                href={helmApi.analyticsCsvUrl(range, libraryId || undefined)}
                download={`helm-analytics-${range}.csv`}
                className="inline-flex items-center gap-1.5 rounded-lg border border-slate-700 bg-slate-800 px-3 py-1.5 text-xs font-medium text-slate-200 hover:bg-slate-700"
              >
                <Download className="h-3.5 w-3.5" /> Export CSV
              </a>
            </>
          )}
        </div>
      </div>

      {tab === 'performance' ? (
        <PerformancePanel libraryId={libraryId} />
      ) : tab === 'inventory' ? (
        <div className="space-y-5">
          <div className="grid grid-cols-1 lg:grid-cols-2 gap-5">
            <TargetCodecProgressWidget libraryId={libraryId || undefined} />
            <LibraryEtaWidget libraryId={libraryId || undefined} />
          </div>
          <InventoryDistributionsWidget libraryId={libraryId || undefined} />
          <NodeLibraryMatrixWidget libraryId={libraryId || undefined} />
          <RecentFailuresWidget libraryId={libraryId || undefined} onOpenJobLog={onOpenJobLog} />
        </div>
      ) : tab === 'resources' ? (
        <div className="space-y-5">
          <ResourceHistoryWidget />
          <WorkerHistoryWidget />
        </div>
      ) : tab === 'annual' ? (
        <AnnualSummaryWidget />
      ) : tab === 'analytics' ? (
        !data || (data.totalFiles === 0 && !data.historySeries?.length && data.legacyEstimateBytes == null) ? (
          <Panel>
            <EmptyState
              icon={<BarChart3 className="h-6 w-6" />}
              title="No analytics data yet"
              description="Scan a library to see video codec, resolution, container, throughput, and space-saving analytics."
            />
          </Panel>
        ) : (
          <div className="space-y-5">
            <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-3">
              <StatCard
                label="Indexed Media Files"
                value={data.totalFiles}
                accent="cyan"
                icon={<BarChart3 className="h-4 w-4" />}
              />
              <StatCard
                label="Indexed Footprint"
                value={formatBytes(data.totalSizeBytes)}
                accent="slate"
                icon={<HardDrive className="h-4 w-4" />}
              />
              <StatCard
                label={`Net Savings (${range.toUpperCase()})`}
                value={formatBytes(data.spaceSavedBytes)}
                sub={`${formatBytes(data.reclaimedBytes)} reclaimed · ${formatBytes(data.growthBytes)} growth`}
                accent={data.spaceSavedBytes < 0 ? 'amber' : 'emerald'}
                icon={<Sparkles className="h-4 w-4" />}
              />
              <StatCard
                label={`Success Rate (${range.toUpperCase()})`}
                value={data.jobsInRange ? `${(data.overallSuccessRatePct ?? 100).toFixed(1)}%` : '—'}
                sub={`${data.jobsInRange ?? 0} finished job(s)`}
                accent={(data.overallSuccessRatePct ?? 100) >= 90 ? 'emerald' : 'amber'}
                icon={<CheckCircle2 className="h-4 w-4" />}
              />
            </div>

            <div className="text-xs leading-5 text-slate-400">
              Net savings include published files and recorded adjustments. Extra copies count as growth.
              {' '}Estimated compression from retained jobs, including staged trials, is{' '}
              <span className="text-slate-200">{formatBytes(data.attemptedSavingsBytes)}</span>.
              {data.legacyEstimateBytes != null && (
                <div>
                  The inventory estimate before storage tracking began was{' '}
                  {formatBytes(data.legacyEstimateBytes)}. It is excluded from net savings.
                </div>
              )}
            </div>

            {/* Historical Time-Series Charts */}
            <div className="grid grid-cols-1 lg:grid-cols-2 gap-5">
              <Panel>
                <PanelHeader
                  title="Net Savings Over Time"
                  subtitle={`Cumulative net MiB (${range.toUpperCase()})`}
                />
                <div className="p-4 h-64">
                  {(data.historySeries?.length ?? 0) === 0 ? (
                    <div className="h-full flex items-center justify-center text-xs text-slate-500">
                      No storage changes or jobs in this time range.
                    </div>
                  ) : (
                    <ResponsiveContainer width="100%" height="100%">
                      <AreaChart
                        data={(data.historySeries ?? []).map((pt) => ({
                          date: pt.date,
                          savedMiB: Number((pt.cumulativeSavedBytes / (1024 * 1024)).toPrecision(5)),
                        }))}
                        margin={{ top: 8, right: 12, left: -8, bottom: 4 }}
                      >
                        <CartesianGrid strokeDasharray="3 3" stroke="var(--color-slate-800)" />
                        <XAxis dataKey="date" stroke="var(--color-slate-400)" fontSize={11} />
                        <YAxis stroke="var(--color-slate-400)" fontSize={11} />
                        <Tooltip
                          itemStyle={{ color: 'var(--color-slate-200)' }}
                          contentStyle={{
                            backgroundColor: 'var(--color-panel)',
                            border: '1px solid var(--color-slate-700)',
                            borderRadius: '8px',
                            fontSize: '12px',
                          }}
                        />
                        <Area
                          type="stepAfter"
                          baseValue={0}
                          dot={{ r: 2 }}
                          dataKey="savedMiB"
                          name="Net savings (MiB)"
                          stroke="#34d399"
                          fill="#34d39933"
                          strokeWidth={2}
                        />
                      </AreaChart>
                    </ResponsiveContainer>
                  )}
                </div>
              </Panel>

              <Panel>
                <PanelHeader
                  title="Daily Job Outcomes"
                  subtitle={`Completed vs failed jobs (${range.toUpperCase()})`}
                />
                <div className="p-4 h-64">
                  {(data.historySeries?.length ?? 0) === 0 ? (
                    <div className="h-full flex items-center justify-center text-xs text-slate-500">
                      No finished jobs in this time range yet.
                    </div>
                  ) : (
                    <ResponsiveContainer width="100%" height="100%">
                      <BarChart
                        data={data.historySeries ?? []}
                        margin={{ top: 8, right: 12, left: -12, bottom: 4 }}
                      >
                        <CartesianGrid strokeDasharray="3 3" stroke="var(--color-slate-800)" />
                        <XAxis dataKey="date" stroke="var(--color-slate-400)" fontSize={11} />
                        <YAxis stroke="var(--color-slate-400)" fontSize={11} allowDecimals={false} />
                        <Tooltip
                          itemStyle={{ color: 'var(--color-slate-200)' }}
                          contentStyle={{
                            backgroundColor: 'var(--color-panel)',
                            border: '1px solid var(--color-slate-700)',
                            borderRadius: '8px',
                            fontSize: '12px',
                          }}
                        />
                        <Bar dataKey="completedJobs" name="Completed" fill="#22d3ee" radius={[4, 4, 0, 0]} />
                        <Bar dataKey="failedJobs" name="Failed" fill="#fb7185" radius={[4, 4, 0, 0]} />
                      </BarChart>
                    </ResponsiveContainer>
                  )}
                </div>
              </Panel>
            </div>

            {/* Per-Node Throughput & Per-Library Savings */}
            <div className="grid grid-cols-1 lg:grid-cols-2 gap-5">
              <Panel>
                <PanelHeader
                  title="Per-Node Throughput & Success Rate"
                  subtitle={`Window: ${range.toUpperCase()}`}
                  icon={<Server className="h-4 w-4 text-cyan-400" />}
                />
                <div className="p-4 overflow-x-auto">
                  {(data.nodeThroughput?.length ?? 0) === 0 ? (
                    <div className="text-xs text-slate-500">No node jobs recorded in this range.</div>
                  ) : (
                    <table className="w-full text-left text-xs">
                      <thead>
                        <tr className="border-b border-slate-800 text-[10px] uppercase tracking-wider text-slate-500">
                          <th className="py-2 pr-3">Node</th>
                          <th className="py-2 pr-3">Completed</th>
                          <th className="py-2 pr-3">Failed</th>
                          <th className="py-2 pr-3">Success</th>
                          <th className="py-2">Net saved</th>
                        </tr>
                      </thead>
                      <tbody className="divide-y divide-slate-800/60">
                        {(data.nodeThroughput ?? []).map((n) => (
                          <tr key={n.nodeId}>
                            <td className="py-2 pr-3 font-medium text-slate-200">{n.nodeName}</td>
                            <td className="py-2 pr-3 font-mono text-emerald-300">{n.completedJobs}</td>
                            <td className="py-2 pr-3 font-mono text-rose-300">{n.failedJobs}</td>
                            <td className="py-2 pr-3 font-mono text-slate-200">
                              {n.completedJobs + n.failedJobs ? `${n.successRatePct.toFixed(1)}%` : '—'}
                            </td>
                            <td className="py-2 font-mono text-cyan-300">
                              {formatBytes(n.spaceSavedBytes)}
                            </td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  )}
                </div>
              </Panel>

              <Panel>
                <PanelHeader
                  title="Net Savings by Library"
                  subtitle={`Current inventory and net savings (${range.toUpperCase()})`}
                  icon={<HardDrive className="h-4 w-4 text-emerald-400" />}
                />
                <div className="p-4 overflow-x-auto">
                  {(data.byLibrary?.length ?? 0) === 0 ? (
                    <div className="text-xs text-slate-500">No libraries indexed yet.</div>
                  ) : (
                    <table className="w-full text-left text-xs">
                      <thead>
                        <tr className="border-b border-slate-800 text-[10px] uppercase tracking-wider text-slate-500">
                          <th className="py-2 pr-3">Library</th>
                          <th className="py-2 pr-3">Files</th>
                          <th className="py-2 pr-3">Current</th>
                          <th className="py-2">Net saved</th>
                        </tr>
                      </thead>
                      <tbody className="divide-y divide-slate-800/60">
                        {(data.byLibrary ?? []).map((l) => (
                          <tr key={l.libraryId}>
                            <td className="py-2 pr-3 font-medium text-slate-200">{l.libraryName}</td>
                            <td className="py-2 pr-3 font-mono text-slate-300">{l.fileCount}</td>
                            <td className="py-2 pr-3 font-mono text-slate-300">
                              {formatBytes(l.currentSizeBytes)}
                            </td>
                            <td className="py-2 font-mono text-cyan-300">
                              {formatBytes(l.spaceSavedBytes)}
                            </td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  )}
                </div>
              </Panel>
            </div>

            {/* Distribution Charts */}
            <div className="grid grid-cols-1 lg:grid-cols-2 gap-5">
              {[
                { title: 'By Video Codec', data: data.byCodec },
                { title: 'By Resolution', data: data.byResolution },
                { title: 'By Container', data: data.byContainer },
                { title: 'By File Status', data: data.byStatus },
              ].map((c) => (
                <Panel key={c.title}>
                  <PanelHeader title={c.title} subtitle="File count distribution" />
                  <div className="p-4 h-64">
                    <ResponsiveContainer width="100%" height="100%">
                      <BarChart data={c.data} margin={{ top: 8, right: 12, left: -12, bottom: 4 }}>
                        <CartesianGrid strokeDasharray="3 3" stroke="var(--color-slate-800)" />
                        <XAxis dataKey="name" stroke="var(--color-slate-400)" fontSize={11} />
                        <YAxis stroke="var(--color-slate-400)" fontSize={11} allowDecimals={false} />
                        <Tooltip
                          itemStyle={{ color: 'var(--color-slate-200)' }}
                          contentStyle={{
                            backgroundColor: 'var(--color-panel)',
                            border: '1px solid var(--color-slate-700)',
                            borderRadius: '8px',
                            fontSize: '12px',
                          }}
                        />
                        <Bar dataKey="count" radius={[6, 6, 0, 0]}>
                          {c.data.map((_, i) => (
                            <Cell key={i} fill={COLORS[i % COLORS.length]} />
                          ))}
                        </Bar>
                      </BarChart>
                    </ResponsiveContainer>
                  </div>
                </Panel>
              ))}
            </div>
          </div>
        )
      ) : (
        <div className="space-y-5">
          <Panel>
            <PanelHeader
              title="Read-Only Duplicate Media Detection"
              subtitle="Identifies exact duplicate copies, same-title/duration duplicates, and separates hardlinks sharing a single inode. Helm never deletes media files automatically."
              icon={<Copy className="h-4 w-4 text-amber-400" />}
              action={
                <div className="flex flex-wrap items-center gap-2">
                  <Button
                    variant="secondary"
                    size="xs"
                    disabled={scanningMode !== null}
                    onClick={() => handleDuplicateScan('sampled')}
                  >
                    <RefreshCw
                      className={`h-3.5 w-3.5 ${scanningMode === 'sampled' ? 'animate-spin' : ''}`}
                    />
                    {scanningMode === 'sampled' ? 'Scanning…' : 'Scan Sampled Hashes'}
                  </Button>
                  <Button
                    variant="primary"
                    size="xs"
                    disabled={scanningMode !== null}
                    onClick={() => handleDuplicateScan('full')}
                  >
                    <RefreshCw
                      className={`h-3.5 w-3.5 ${scanningMode === 'full' ? 'animate-spin' : ''}`}
                    />
                    {scanningMode === 'full' ? 'Hashing…' : 'Scan Full SHA-256'}
                  </Button>
                </div>
              }
            />
            <div className="p-4 grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-3">
              <StatCard
                label="Exact Content Duplicates"
                value={dupReport?.totalExactDuplicateGroups ?? 0}
                sub={`${dupReport?.hashedFiles ?? 0}/${dupReport?.totalIndexedFiles ?? 0} fingerprinted`}
                accent={(dupReport?.totalExactDuplicateGroups ?? 0) > 0 ? 'rose' : 'emerald'}
                icon={<Copy className="h-4 w-4" />}
              />
              <StatCard
                label="Possible matches"
                value={dupReport?.totalPropertyDuplicateGroups ?? 0}
                sub="Similar metadata or sampled hashes"
                accent={(dupReport?.totalPropertyDuplicateGroups ?? 0) > 0 ? 'amber' : 'slate'}
                icon={<BarChart3 className="h-4 w-4" />}
              />
              <StatCard
                label="Hardlink Groups"
                value={dupReport?.totalHardlinkGroups ?? 0}
                sub="Same inode (0 extra disk space)"
                accent="cyan"
                icon={<Link2 className="h-4 w-4" />}
              />
              <StatCard
                label="Est. Reclaimable Space"
                value={formatBytes(dupReport?.estimatedReclaimableBytes ?? 0)}
                sub="Excludes shared-inode hardlinks"
                accent="amber"
                icon={<HardDrive className="h-4 w-4" />}
              />
            </div>
          </Panel>

          <Panel>
            <PanelHeader
              title="Exact Byte Duplicates (Distinct Inodes)"
              subtitle="Files with identical SHA-256 fingerprints stored as separate physical copies"
            />
            <div className="p-4">
              {renderDuplicateGroupList(
                dupReport?.exactHashGroups ?? [],
                'No exact byte duplicates found. Run a sampled or full hash scan above to fingerprint indexed files.',
                'rose',
              )}
            </div>
          </Panel>

          <Panel>
            <PanelHeader
              title="Possible matches"
              subtitle="Sampled fingerprints or a similar title and duration suggest a match. Verify with a full hash scan."
            />
            <div className="p-4">
              {renderDuplicateGroupList(
                dupReport?.propertyGroups ?? [],
                'No media property duplicates detected.',
                'amber',
              )}
            </div>
          </Panel>

          <Panel>
            <PanelHeader
              title="Hardlinks (Shared Inode — Informational)"
              subtitle="Multiple directory paths pointing to the same physical disk inode; deleting one link does not reclaim space while another exists"
              icon={<Link2 className="h-4 w-4 text-cyan-400" />}
            />
            <div className="p-4">
              {renderDuplicateGroupList(
                dupReport?.hardlinkGroups ?? [],
                'No hardlink groups detected (run a hash scan to populate inode keys).',
                'cyan',
              )}
            </div>
          </Panel>
        </div>
      )}
    </div>
  );
}
