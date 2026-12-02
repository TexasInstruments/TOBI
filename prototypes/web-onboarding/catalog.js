/* Both the board installer and the offline preview supply images in console display order. */
window.tobiCatalogList = function (images, {sizeLabel, choose, disabled = false}) {
  const list = document.createElement('div');
  list.className = 'catalog-list';
  const groups = new Map();
  for (const [index, image] of images.entries()) {
    const category = image.category?.trim() || 'Other';
    let section = groups.get(category);
    if (!section) {
      section = document.createElement('section');
      const heading = document.createElement('h3');
      heading.id = 'catalog-group-' + index;
      heading.textContent = category;
      section.setAttribute('aria-labelledby', heading.id);
      section.append(heading);
      list.append(section);
      groups.set(category, section);
    }
    const row = document.createElement('button');
    row.type = 'button';
    row.className = 'catalog-row';
    row.id = 'image-' + index;
    row.value = image.id || '';
    row.disabled = disabled;
    row.addEventListener('click', () => choose(image, index));
    const copy = document.createElement('span');
    copy.className = 'row-copy';
    const title = document.createElement('span');
    title.className = 'catalog-name';
    const name = document.createElement('strong');
    name.textContent = image.name;
    title.append(name);
    if (image.recommended) {
      const label = document.createElement('span');
      label.className = 'catalog-recommended';
      label.textContent = 'Recommended';
      title.append(' ', label);
    }
    copy.append(title);
    const meta = [image.version, image.channel, image.format, sizeLabel(image)].filter(Boolean);
    if (meta.length) {
      const detail = document.createElement('small');
      detail.textContent = meta.join(' · ');
      copy.append(detail);
    }
    row.append(copy);
    section.append(row);
  }
  return list;
};
