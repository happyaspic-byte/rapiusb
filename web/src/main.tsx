import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import './styles/tokens.css';
import { AdminApp } from './admin/AdminApp';
import { DesktopApp } from './desktop/DesktopApp';

function RootRouter() {
  const path = window.location.pathname;
  if (path === '/desktop' || path.startsWith('/desktop/')) {
    return <DesktopApp />;
  }
  return <AdminApp />;
}

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <RootRouter />
  </StrictMode>
);
