// A desktop app, not a web page: no browser menu, reload or print (WebView2 and WebKitGTK offer them).
// Text fields keep theirs, for paste.
addEventListener('contextmenu', (e) => {
  if (!(e.target instanceof Element) || !e.target.closest('input, textarea')) e.preventDefault();
});
addEventListener('keydown', (e) => {
  const mod = e.ctrlKey || e.metaKey;
  const key = e.key.toLowerCase();
  if (e.key === 'F5' || (mod && (key === 'r' || key === 'p'))) e.preventDefault();
});
