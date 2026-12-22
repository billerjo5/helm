import { failureAdvice } from '../lib/failureAdvice';

export function FailureAdvice({message, expanded = false}: {message: string; expanded?: boolean}) {
  const hint = failureAdvice(message);
  return (
    <div className="mt-1 max-w-md whitespace-normal break-words text-[11px] leading-relaxed">
      {hint && <>
        <p className="font-medium text-amber-300">{hint.cause}</p>
        <p className="text-slate-300">{hint.remedy}</p>
      </>}
      {expanded || !hint
        ? <p className="text-rose-300">{message}</p>
        : <details className="text-rose-300"><summary className="cursor-pointer">Original error</summary>{message}</details>}
    </div>
  );
}
