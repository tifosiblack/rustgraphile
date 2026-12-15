-- Fixture for the `postgis` plugin. The postgis image installs PostGIS into `public` before this file
-- runs (10_postgis.sh). Reinstall it in its own schema, so that the introspected `public` schema does
-- not pick up its functions, and the plugin must qualify them.

DROP EXTENSION IF EXISTS postgis_topology CASCADE;
DROP EXTENSION IF EXISTS postgis_tiger_geocoder CASCADE;
DROP EXTENSION IF EXISTS postgis CASCADE;
DROP EXTENSION IF EXISTS fuzzystrmatch;

CREATE SCHEMA gis;
CREATE EXTENSION postgis SCHEMA gis;

CREATE TABLE public.places (
    id        integer PRIMARY KEY,
    name      text NOT NULL,
    location  gis.geometry(Point, 4326),
    route     gis.geometry(LineString, 4326),
    area      gis.geometry(Polygon, 4326),
    shape     gis.geometry,
    spot      gis.geography(Point, 4326),
    elevated  gis.geometry(PointZ, 4326),
    scene     gis.geometry(GeometryCollection, 4326),
    multi     gis.geometry(MultiPolygon, 3857)
);

INSERT INTO public.places (id, name, location, route, area, shape, spot, elevated, scene, multi) VALUES
(1, 'Cafe',
    'SRID=4326;POINT(8.5 47.5)',
    'SRID=4326;LINESTRING(0 0, 1 1, 2 0)',
    'SRID=4326;POLYGON((0 0, 4 0, 4 4, 0 4, 0 0), (1 1, 2 1, 2 2, 1 2, 1 1))',
    'SRID=4326;LINESTRING(0 0, 1 1)',
    'SRID=4326;POINT(-0.12 51.5)',
    'SRID=4326;POINT Z (1 2 3)',
    'SRID=4326;GEOMETRYCOLLECTION(POINT(1 2), LINESTRING(0 0, 1 1))',
    'SRID=3857;MULTIPOLYGON(((0 0, 1000 0, 1000 1000, 0 0)))'),
(2, 'Nowhere', NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL);

-- Filters on unindexed columns are omitted by default, so the filtered columns have GiST indexes, as
-- PostGIS usually has.
CREATE INDEX places_location_idx ON public.places USING gist (location);
CREATE INDEX places_route_idx ON public.places USING gist (route);
CREATE INDEX places_spot_idx ON public.places USING gist (spot);
CREATE INDEX places_multi_idx ON public.places USING gist (multi);
