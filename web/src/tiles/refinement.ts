/** The parts of deck.gl's Tile2DHeader a refinement strategy touches. */
export type RefinableTile = {
  isSelected: boolean;
  isVisible: boolean;
  content: unknown;
};

/**
 * TileLayer refinement strategy for live data: show exactly the selected tiles that have
 * content, including stale content that is being refreshed, and never placeholders.
 *
 * Why not deck's 'best-available': a live refresh reloads every tile, and deck treats a
 * reloading tile as not loaded, so translucent ancestor placeholders get stacked under it.
 * Worse, in deck.gl 9.4 `Tileset2D.reloadAll()` drops non-selected tiles from its cache
 * without rebuilding its render list, so a placeholder that was visible at that moment keeps
 * `isVisible = true` and is drawn forever. Never marking non-selected tiles visible avoids both;
 * the cost is a brief gap while tiles at a new zoom load.
 */
export function keepContentRefinement(tiles: RefinableTile[]): void {
  for (const t of tiles) t.isVisible = t.isSelected && t.content != null;
}
