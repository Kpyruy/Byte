const svg = 'http://www.w3.org/2000/svg'
const lines = {
  overview: 'M3 10.5 12 3l9 7.5V20a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1zM9 21v-7h6v7',
  modules: 'm12 3 8 4.5-8 4.5-8-4.5L12 3zM4 12l8 4.5 8-4.5M4 16.5l8 4.5 8-4.5',
  settings: 'M4 7h3m4 0h9M4 12h10m4 0h2M4 17h3m4 0h9M7 5v4m7 1v4m-7 1v4',
  terminal: 'm6 7 5 5-5 5m7 0h5',
  arrow: 'm9 6 6 6-6 6',
  chevron: 'm6 9 6 6 6-6',
  eye: 'M2 12s3.5-6 10-6 10 6 10 6-3.5 6-10 6-10-6-10-6zm13 0a3 3 0 1 1-6 0 3 3 0 0 1 6 0z',
  eyeSlash: 'm4 4 16 16',
  close: 'm7 7 10 10M17 7 7 17',
  sun: 'M12 2v2m0 16v2M2 12h2m16 0h2M4.93 4.93l1.42 1.42m11.3 11.3 1.42 1.42m0-14.14-1.42 1.42M6.35 17.65l-1.42 1.42M16 12a4 4 0 1 1-8 0 4 4 0 0 1 8 0z',
  moon: 'M20.9 13A9 9 0 0 1 11 3.1 9 9 0 1 0 20.9 13Z',
  chip: 'M7 6h10a1 1 0 0 1 1 1v10a1 1 0 0 1-1 1H7a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1Zm3 4h4v4h-4zM10 3v3m4-3v3m-4 12v3m4-3v3M3 10h3m-3 4h3m12-4h3m-3 4h3',
  memory: 'M3 7h18v10H3zM6 17v2m4-2v2m4-2v2m4-2v2M6.5 10.5h2v3h-2zm4.5 0h2v3h-2zm4.5 0h2v3h-2z',
  clock: 'M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0ZM12 7v5l3 2',
  image: 'M5 4h14a1 1 0 0 1 1 1v14a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V5a1 1 0 0 1 1-1Zm-1 12 4.5-4 3.5 3 3.5-4 4.5 5m-10-8h.01',
  globe: 'M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0zM3 12h18m-9-9c2.4 2.5 3.5 5.5 3.5 9s-1.1 6.5-3.5 9c-2.4-2.5-3.5-5.5-3.5-9S9.6 5.5 12 3z',
  check: 'm5 12 4 4L19 6',
  alert: 'M12 9v4m0 4h.01M10.3 4.9 3.2 18a1 1 0 0 0 .9 1.5h15.8a1 1 0 0 0 .9-1.5L13.7 4.9a2 2 0 0 0-3.4 0z',
  qr: 'M3 3h7v7H3zm11 0h7v7h-7zM3 14h7v7H3zm11 0h3v3h-3zm7 0v7h-7m0-4v4',
  phone: 'M7 3h10a1 1 0 0 1 1 1v16a1 1 0 0 1-1 1H7a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1zm4 14h2',
  lock: 'M6 11h12a1 1 0 0 1 1 1v7a1 1 0 0 1-1 1H6a1 1 0 0 1-1-1v-7a1 1 0 0 1 1-1zm2 0V8a4 4 0 0 1 8 0v3',
} as const

export type Icon = keyof typeof lines
export function icon(name: Icon) {
  const shape = document.createElementNS(svg, 'svg')
  shape.setAttribute('viewBox', '0 0 24 24')
  shape.setAttribute('class', 'icon')
  shape.setAttribute('aria-hidden', 'true')
  const path = document.createElementNS(svg, 'path')
  path.setAttribute('d', lines[name])
  shape.append(path)
  return shape
}
