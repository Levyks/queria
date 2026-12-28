const safe = (text: string) => text.replaceAll('&', '&amp;').replaceAll('<', '&lt;');

/** Text with `code` between backticks, as HTML. */
export const ticks = (text: string) => safe(text).replace(/`([^`]+)`/g, '<code>$1</code>');
