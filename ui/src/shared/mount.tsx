// Starts one window: the desktop guards, the platform, then React.
import './desktop';
import { StrictMode, type ReactNode } from 'react';
import { createRoot } from 'react-dom/client';
import { PlatformContext } from './platform';
import { commands } from './tauri';

export async function mount(app: ReactNode) {
  const platform = await commands.platform();
  const root = document.getElementById('root');
  if (!root) throw new Error('missing #root');
  createRoot(root).render(
    <StrictMode>
      <PlatformContext value={platform}>{app}</PlatformContext>
    </StrictMode>,
  );
}
