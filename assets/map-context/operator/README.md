# Offline operator map

The native console draws relief, water, roads, labels and seismic overlays with the same geographic camera. It loads the world overview first and decodes requested regional sheets in the background. The application uses the installed assets without an online tile service.

## Coverage and sources

| Area | Packaged relief | Water and land cover |
| --- | --- | --- |
| World | Natural Earth Shaded Relief Basic, 8,192 × 4,096 plus smaller zoom levels | Natural Earth 1:10m land and lakes. The source geometry sets the achievable shoreline detail. |
| Western US and Japan | Mapzen Terrain Tiles, zoom 8. The western sheet has 2,080 × 1,920 samples and Japan has 3,920 × 3,360. | World geometry outside the regional detail areas below. |
| Southern California | USGS 3DEP multidirectional hillshade, 4,000 × 3,200, about 140–174 m per sample in this extent. | WorldCover permanent water at about 148 m north–south spacing. |
| South Bay | USGS 3DEP multidirectional hillshade, 4,000 × 2,900, about 46 × 56 m per sample. | U.S. Census Bureau 2025 TIGER/Line land, water, park and airport outlines. Original simplified rings retain about 20 m detail. Roads and place labels use TIGER/Line and USGS GNIS. |
| Metropolitan France | Mapzen terrain, zoom 9, 3,925 × 2,625. The southeastern sheet uses zoom 10, 1,980 × 2,220. | WorldCover water at about 148 m north–south spacing, with about 37 m sampling around the Provence coast and Lake Geneva. |
| Ogasawara | Mapzen terrain, zoom 11, 650 × 1,105. | Island shorelines from the January 2026 Tokyo land polygons published by Japan’s Ministry of Land, Infrastructure, Transport and Tourism (MLIT). |

Mapzen Terrarium heights are decoded before shading. The builder computes slopes using the ground spacing at each Mercator latitude and resamples to the geographic output grid using Lanczos. USGS supplies the two Californian multidirectional shades directly in EPSG:4326. The exact extents and pixel dimensions are in the build recipe. [Terrain Tiles and data sources](https://registry.opendata.aws/terrain-tiles/) · [Provider credits](https://github.com/tilezen/joerd/blob/master/docs/attribution.md) · [USGS 3DEP service](https://elevation.nationalmap.gov/arcgis/rest/services/3DEPElevation/ImageServer)

Regional water polygons trace the permanent-water class in ESA WorldCover 10 m 2021 v200 at the specified display spacings. Unknown coverage retains the broader land and lake geometry. The local Census shoreline takes precedence in the South Bay. WorldCover omits the Ogasawara tiles. For those islands the builder transforms MLIT’s January 2026 administrative land polygons from JGD2011 to WGS84, dissolves shared boundaries and extracts the coast. [MLIT source and CC BY 4.0 terms](https://nlftp.mlit.go.jp/ksj/gml/datalist/KsjTmplt-N03-2026.html) The build clips polygons with their islands and holes, triangulates the fills and preserves the real boundaries for antialiasing. Map-scale generalization, survey date and classification affect the position of a shoreline. [ESA WorldCover 2021 v200](https://doi.org/10.5281/zenodo.7254221) · [License, attribution and data access](https://esa-worldcover.org/en/data-access) · [Creative Commons Attribution 4.0](https://creativecommons.org/licenses/by/4.0/) · [TIGER/Line 2025](https://www2.census.gov/geo/tiger/TIGER2025/) · [USGS GNIS](https://www.usgs.gov/us-board-on-geographic-names/download-gnis-data)

The bundled Natural Earth land, lakes and populated places come from vector release 5.1.2. Shaded Relief Basic and the global vectors are public-domain geography. [Western source identities](../western-us/README.md) · [Natural Earth terms](https://www.naturalearthdata.com/about/terms-of-use/)

## Rendering

A 512-sample texture tile carries four neighbouring source samples on each side. The GPU can reconstruct across a tile edge without introducing a seam. Area-filtered levels reduce fine relief before display. The native shader uses nine bilinear samples for Catmull–Rom bicubic magnification. A two-lobe elliptical Jinc-windowed filter is also available for comparison. Both constrain ringing to the local source range. At extreme magnification unsupported terrain contrast fades into the map paper. Fine water geometry, roads, labels and station marks remain visible. The day and night palettes share the same data. Scientific intensity cells follow their published grid and support.

## Reproduction

Use Python with Pillow, NumPy, SciPy, pyshp, Shapely, mapbox-earcut, rasterio and contourpy. Commands run from this directory. The cache contains public map sources.

1. Put the pinned Natural Earth `land.zip`, `lakes.zip`, `SR_HR.zip` and `places.geojson` into `INPUTS`. Run `python build.py INPUTS` for the world images and place labels.
2. Run `python build_relief.py CACHE/relief --fetch`. The builder verifies every source against `relief-sources.sha256` before writing regional relief. Omit `--fetch` to rebuild offline.
3. Run `python regional_water.py CACHE/water` to retrieve the pinned MLIT Tokyo polygons, read the prescribed windows from the public WorldCover COGs and verify the classification masks. Run `python build_water.py INPUTS CACHE/water` to rebuild the geographic mesh. Source hashes, bounds, grid orientation and class meanings are explicit. The packaged `south-bay.json` has SHA-256 `354f6c7c53bb97b55149e5d60746024468c36156e386fb5e1596c20251a14941`.

WorldCover regional water is adapted from © ESA WorldCover project 2021, containing modified Copernicus Sentinel data (2021) processed by the ESA WorldCover consortium. See the distributed NOTICE for terrain credits. [NOTICE](../../../NOTICE)
