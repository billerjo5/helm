import type { MediaFile, StagingResult } from '../types/helm.ts';

export type ReviewFile = Pick<MediaFile, 'id' | 'absPath' | 'status' | 'stagedAt'>;

export function sizeComparison(source: number, output: number) {
  const difference = output - source;
  return (source > 0 ? (100 * output / source).toFixed(2) + '% of original · ' : '') +
    (difference > 0 ? '+' : '') + difference.toLocaleString() + ' bytes';
}

// Keep the snapshot fixed. A changed or missing candidate must not silently
// turn into a verdict on whatever happens to be staged when its turn comes.
export async function submitReviews(files: ReviewFile[],
  send: (versions: Record<string, string>) => Promise<{results: StagingResult[]}>,
  progress: (results: StagingResult[]) => void) {
  const completed: StagingResult[] = [];
  for (let i = 0; i < files.length; i += 200) {
    const versions = Object.fromEntries(files.slice(i, i + 200).map(f => [f.id, f.stagedAt ?? '']));
    const response = await send(versions);
    completed.push(...response.results);
    progress([...completed]);
  }
  return completed;
}
