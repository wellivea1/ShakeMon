# Station selection inventory

The selector includes 4,184 EarthScope station locations and 477 Epos-France / Résif locations. The December 1, 2026 SeedLink INFO inventories listed 4,198 and 477 station identities respectively. The table joins each identity to an open station epoch spanning December 3, 2026 in its provider's FDSN station service. Fourteen EarthScope identities had no matching location. The latest matching epoch supplies the display position and name. An identity available through two services has one entry per provider.

Coordinates are rounded to five decimal places for map selection. Scientific processing uses the separately retrieved, pinned instrument responses and actual waveform receipts. Network operators retain credit for their data. Résif data are distributed under CC BY 4.0. [EarthScope station service](https://service.earthscope.org/fdsnws/station/1/) · [Epos-France station service](https://ws.resif.fr/fdsnws/station/1/) · [Epos-France data access](https://seismology.epos-france.fr/) · [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/)

The tab-separated columns are provider, network, station, latitude, longitude and station name. Three entries have no name in the provider response and omit that field. The provider identifiers are `earthscope` and `resif`.

The archived INFO SHA-256 values and the coordinate query URLs and response hashes are recorded in [the acquisition receipt](sources.json).
