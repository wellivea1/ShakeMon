# Western US display context

The native console overlays offline shaded relief, major roads and populated places for 125°W to 112°W and 31°N to 43°N on its bundled global vector basemap. The overlay follows the map camera. Scientific sampling, original grid dimensions, station selection and hazard calculations are independent of these display assets.

| Input | Original bytes | Use |
| --- | --- | --- |
| [Natural Earth Shaded Relief Basic](https://www.naturalearthdata.com/downloads/10m-raster-data/10m-shaded-relief/) | [SR_HR.zip](https://naturalearth.s3.amazonaws.com/10m_raster/SR_HR.zip), archive version file 2.0.0 | Native-resolution geographic crop of the 21,600 × 10,800 grayscale raster, 60 pixels per degree. |
| [Natural Earth Roads](https://www.naturalearthdata.com/downloads/10m-cultural-vectors/roads/) | [Roads archive, vector tag 5.1.2](https://naturalearth.s3.amazonaws.com/5.1.2/10m_cultural/ne_10m_roads.zip) | Major highways through scale rank 6, drawn in the regional extent. Coordinates round to four decimal places. |
| [Natural Earth populated places](https://www.naturalearthdata.com/downloads/10m-cultural-vectors/10m-populated-places/) | [Simple places, vector tag 5.1.2](https://raw.githubusercontent.com/nvkelso/natural-earth-vector/v5.1.2/geojson/ne_10m_populated_places_simple.geojson) | Original point geometry and place names, ordered by scale rank and population for label placement. |

Natural Earth releases its raster and vector data into the public domain. The cartography is generalized for regional orientation. [Natural Earth terms](https://www.naturalearthdata.com/about/terms-of-use/)

To reproduce the bundled assets, place the three original files in a local directory as `SR_HR.zip`, `roads.zip` and `places.geojson`. Run `python build.py INPUT_DIRECTORY` with Pillow 13.0.0 and pyshp 2.3.1. The offline builder verifies all three SHA-256 digests and the raster world file before writing the crop and vector data.
