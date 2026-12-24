// Small PDF and Word files for the checks, also hostile ones.
import zlib from 'node:zlib';

/// Pages with these content streams; `objects` come after them ([dictionary, data] or a dictionary), `trailer` goes into the trailer.
export function pdf(pages, { objects = [], resources = '', trailer = '' } = {}) {
  const stream = (dict, data) => Buffer.concat([Buffer.from(`<< ${dict} /Length ${data.length} >>\nstream\n`), Buffer.from(data), Buffer.from('\nendstream')]);
  const all = [
    '<< /Type /Catalog /Pages 2 0 R >>',
    `<< /Type /Pages /Count ${pages.length} /Kids [${pages.map((_, i) => `${4 + i * 2} 0 R`).join(' ')}] /MediaBox [0 0 600 800] /Resources << /Font << /F1 3 0 R >> ${resources} >> >>`,
    '<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>',
    ...pages.flatMap((p, i) => [`<< /Type /Page /Parent 2 0 R /Contents ${5 + i * 2} 0 R >>`, stream('', p)]),
    ...objects.map((o) => (Array.isArray(o) ? stream(...o) : o)),
  ];
  const parts = [Buffer.from('%PDF-1.4\n')];
  const offsets = [];
  let at = parts[0].length;
  all.forEach((o, i) => {
    offsets.push(at);
    const part = Buffer.concat([Buffer.from(`${i + 1} 0 obj\n`), Buffer.from(o), Buffer.from('\nendobj\n')]);
    parts.push(part);
    at += part.length;
  });
  const xref = offsets.map((o) => `${String(o).padStart(10, '0')} 00000 n \n`).join('');
  parts.push(Buffer.from(`xref\n0 ${all.length + 1}\n0000000000 65535 f \n${xref}trailer\n<< /Size ${all.length + 1} /Root 1 0 R ${trailer} >>\nstartxref\n${at}\n%%EOF\n`));
  return Buffer.concat(parts);
}

/// One page of text.
export const page = (text) => `BT /F1 12 Tf 50 700 Td (${text}) Tj ET`;

export const lockedPdf = () => pdf([page('secret')], {
  objects: [`<< /Filter /Standard /V 1 /R 2 /P -4 /O <${'11'.repeat(32)}> /U <${'22'.repeat(32)}> >>`],
  trailer: '/ID [<0102> <0102>] /Encrypt 6 0 R',
});

const form = '/Type /XObject /Subtype /Form /BBox [0 0 9 9]';
/// 40 forms that each draw the next one twice: 2^40 steps.
export function endlessPdf() {
  const forms = Array.from({ length: 40 }, (_, i) => [form, i < 39 ? `/X${i + 1} Do /X${i + 1} Do` : '']);
  return pdf(['/X0 Do'], { objects: forms, resources: `/XObject << ${forms.map((_, i) => `/X${i} ${6 + i} 0 R`).join(' ')} >>` });
}
/// A form that draws itself.
export const recursivePdf = () => pdf(['/X0 Do'], { objects: [[form, '/X0 Do']], resources: '/XObject << /X0 6 0 R >>' });
/// 1.5 GB of text in a few MB, more than the process may use.
export function hugePdf() {
  const part = zlib.deflateRawSync(Buffer.alloc(64 << 20, ' '), { finishFlush: zlib.constants.Z_FULL_FLUSH });
  const data = Buffer.concat([Buffer.from([0x78, 0x9c]), ...Array(24).fill(part), Buffer.from([3, 0])]);
  return pdf(['/X0 Do'], { objects: [[form + ' /Filter /FlateDecode', data]], resources: '/XObject << /X0 6 0 R >>' });
}

/// A Word file with these paragraphs, the first one a heading.
export function docx(...paragraphs) {
  const p = (t, i) => `<w:p>${i ? '' : '<w:pPr><w:outlineLvl w:val="0"/></w:pPr>'}<w:r><w:t>${t}</w:t></w:r></w:p>`;
  const xml = Buffer.from(`<?xml version="1.0"?><w:document xmlns:w="w"><w:body>${paragraphs.map(p).join('')}</w:body></w:document>`);
  const name = Buffer.from('word/document.xml'), data = zlib.deflateRawSync(xml);
  const about = Buffer.alloc(26); // what both headers of a zip entry share
  about.writeUInt16LE(20, 0);
  about.writeUInt16LE(8, 4);
  about.writeUInt16LE(0x21, 8);
  about.writeUInt32LE(zlib.crc32(xml), 10);
  about.writeUInt32LE(data.length, 14);
  about.writeUInt32LE(xml.length, 18);
  about.writeUInt16LE(name.length, 22);
  const local = Buffer.concat([Buffer.from('PK\x03\x04'), about, name, data]);
  const central = Buffer.concat([Buffer.from('PK\x01\x02\x14\x00'), about, Buffer.alloc(14), name]);
  const end = Buffer.alloc(18);
  end.writeUInt16LE(1, 4);
  end.writeUInt16LE(1, 6);
  end.writeUInt32LE(central.length, 8);
  end.writeUInt32LE(local.length, 12);
  return Buffer.concat([local, central, Buffer.from('PK\x05\x06'), end]);
}
