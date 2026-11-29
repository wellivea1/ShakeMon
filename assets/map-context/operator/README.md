# Offline operator map

The north-up terrain indices are geographic display assets. They carry no shaking values, waveform samples, or private sites. The console projects visible terrain tiles, roads, labels, station positions and scientific grids through the same camera. Background decoding and a bounded GPU texture cache support offline pan and zoom.

| Input | Source |
| --- | --- |
| World land and lakes | Natural Earth 1:10m physical vectors, tag 5.1.2. [Land archive](https://naturalearth.s3.amazonaws.com/5.1.2/10m_physical/ne_10m_land.zip) · [Lakes archive](https://naturalearth.s3.amazonaws.com/5.1.2/10m_physical/ne_10m_lakes.zip) |
| Global and regional relief and place names | Natural Earth Shaded Relief Basic and populated places. The indexed relief is clipped separately for the western US and Japan. The regional road source and original file identities are shared with the [western US context](../western-us/README.md). |
| South Bay land, water and roads | U.S. Census Bureau 2025 TIGER/Line national coastline, California primary and secondary roads, Los Angeles, Orange and Ventura County area water and roads, and California area landmarks. Rings are simplified to about 20 m and roads to about 30–50 m. The street sample is generalized. [2025 TIGER/Line](https://www2.census.gov/geo/tiger/TIGER2025/) |
| South Bay names and terrain | USGS Geographic Names Information System California names and USGS 3DEP multidirectional hillshade. The two bay label positions are placed in open water. The original point coordinates remain in the geographic source. [GNIS](https://www.usgs.gov/us-board-on-geographic-names/download-gnis-data) · [3DEP image service](https://elevation.nationalmap.gov/arcgis/rest/services/3DEPElevation/ImageServer) |

The South Bay source is bounded by 119.30°W, 33.10°N, 117.30°W and 34.55°N. The archived 3DEP export uses EPSG:4326 at 1400 × 1015. The bundled `south-bay.json` contains only geographic geometry, names, source and extent. Its SHA-256 is `354f6c7c53bb97b55149e5d60746024468c36156e386fb5e1596c20251a14941`.

To reproduce the texture and label assets, put `land.zip`, `lakes.zip`, `SR_HR.zip`, `places.geojson`, and the original `south-bay-hillshade.png` into a local directory. Run `python build.py INPUT_DIRECTORY` with Pillow, NumPy and pyshp. The builder verifies source hashes. An index encodes water or a terrain material and a shade level. Both palettes use the same coastline and relief. Missing scientific cells have no impact on the underlying cartography.

Made with Natural Earth and US federal geographic data. [Natural Earth public-domain terms](https://www.naturalearthdata.com/about/terms-of-use/) · [Census geographic documentation](https://www.census.gov/geographies/mapping-files/time-series/geo/tiger-line-file.html) · [USGS 3DEP](https://www.usgs.gov/3d-elevation-program/about-3dep-products-services)
