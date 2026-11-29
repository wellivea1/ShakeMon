# SPDX-License-Identifier: GPL-3.0-only

from io import BytesIO
from pathlib import Path
from runpy import run_path
from unittest import TestCase
from zipfile import ZipFile


verify_region_geography = run_path(
    Path(__file__).with_name("stage-windows-runtime.py")
)["verify_region_geography"]


class RegionGeographyTest(TestCase):
    def setUp(self):
        self.station = {
            "id": "XF.SCA1.00", "lat": 34.42, "lon": -118.52,
            "channels": ["HHZ", "HHN", "HHE"],
        }
        self.region = {
            "id": "southern-california", "extent": [-121.2, 31.55, -115.1, 36.4],
            "stations": [self.station],
        }

    def verify(self, east_latitude=34.42):
        channels = "".join(
            f'<Channel code="{code}" locationCode="00">'
            f'<Latitude>{east_latitude if code == "HHE" else 34.42}</Latitude>'
            '<Longitude>-118.52</Longitude></Channel>'
            for code in self.station["channels"]
        )
        metadata = (
            '<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1">'
            '<Network code="XF"><Station code="SCA1">'
            '<Latitude>34.42</Latitude><Longitude>-118.52</Longitude>'
            f'{channels}</Station></Network></FDSNStationXML>'
        )
        with ZipFile(BytesIO(), "w") as archive:
            archive.writestr("stations.xml", metadata)
            verify_region_geography(archive, "stations.xml", self.region)

    def test_catalog_matches_original_station_position(self):
        self.verify()
        self.station["lat"] = 34.67
        with self.assertRaisesRegex(ValueError, "position differs from StationXML"):
            self.verify()

    def test_extent_must_contain_the_station(self):
        self.region["extent"][2] = -119.0
        with self.assertRaisesRegex(ValueError, "outside the region extent"):
            self.verify()

    def test_channel_coordinates_must_agree_with_the_catalog(self):
        with self.assertRaisesRegex(ValueError, "position differs from StationXML"):
            self.verify(east_latitude=34.43)
