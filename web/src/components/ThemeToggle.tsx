import { useState } from 'react';
import { Moon, Sun } from 'lucide-react';
import { Button } from './ui';

export function ThemeToggle() {
  const [light, setLight] = useState(() => document.documentElement.classList.contains('light'));
  const label = light ? 'Switch to dark theme' : 'Switch to light theme';
  const Icon = light ? Moon : Sun;

  function toggle() {
    const next = !light;
    document.documentElement.classList.toggle('light', next);
    setLight(next);
    try {
      localStorage.setItem('helm-theme', next ? 'light' : 'dark');
    } catch {
      // The current tab still works when browser storage is blocked.
    }
  }

  return (
    <Button type="button" variant="ghost" title={label} aria-label={label} onClick={toggle}>
      <Icon className="h-4 w-4" aria-hidden />
    </Button>
  );
}
