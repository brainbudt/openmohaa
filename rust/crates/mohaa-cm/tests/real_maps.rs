mod support;

use mohaa_cm::{CollisionMap, TraceResult};
use support::{ALLIED_ASSAULT, BREAKTHROUGH, SPEARHEAD, extract, queries};

struct Expected {
    fixture: (&'static str, &'static str),
    version: i32,
    counts: [usize; 7],
    visibility: [usize; 2],
    entity_bytes: usize,
    areas: usize,
}

const MAPS: [Expected; 3] = [
    Expected {
        fixture: ALLIED_ASSAULT,
        version: 19,
        counts: [215, 18268, 1865, 1893, 10327, 3976, 27],
        visibility: [699, 88],
        entity_bytes: 25857,
        areas: 8,
    },
    Expected {
        fixture: SPEARHEAD,
        version: 21,
        counts: [499, 55594, 9156, 9480, 25025, 8014, 323],
        visibility: [4868, 616],
        entity_bytes: 240699,
        areas: 7,
    },
    Expected {
        fixture: BREAKTHROUGH,
        version: 21,
        counts: [557, 63652, 1789, 2133, 19170, 12236, 343],
        visibility: [1208, 152],
        entity_bytes: 315258,
        areas: 5,
    },
];

fn assert_trace_bits(actual: TraceResult, expected: TraceResult, context: impl std::fmt::Debug) {
    let float_bits = |result: TraceResult| {
        [
            result.fraction.to_bits(),
            result.endpos[0].to_bits(),
            result.endpos[1].to_bits(),
            result.endpos[2].to_bits(),
            result.plane.normal[0].to_bits(),
            result.plane.normal[1].to_bits(),
            result.plane.normal[2].to_bits(),
            result.plane.dist.to_bits(),
        ]
    };
    assert_eq!(actual, expected, "{context:?}");
    assert_eq!(float_bits(actual), float_bits(expected), "{context:?}");
}

#[test]
#[ignore = "requires the three game archives and unzip"]
fn installed_maps_match_scalar_brush_queries() {
    for expected in MAPS {
        let bytes = extract(expected.fixture);
        let map = CollisionMap::from_bsp_bytes(&bytes)
            .unwrap_or_else(|error| panic!("{}: {error}", expected.fixture.1));
        assert_eq!(map.version(), expected.version);
        assert_eq!(
            [
                map.shaders().len(),
                map.planes().len(),
                map.nodes().len(),
                map.leaves().len(),
                map.leaf_brushes().len(),
                map.brushes().len(),
                map.models().len(),
            ],
            expected.counts
        );
        assert_eq!(map.num_areas(), expected.areas);
        assert_eq!(map.num_clusters(), expected.visibility[0]);
        let clusters = map.num_clusters();
        let cluster_bytes = expected.visibility[1];
        let vis_slot = 12 + 15 * 8;
        let vis_start =
            i32::from_le_bytes(bytes[vis_slot..vis_slot + 4].try_into().unwrap()) as usize;
        for cluster in 0..clusters {
            let row = map.cluster_pvs(cluster as i32).unwrap();
            let start = vis_start + 8 + cluster * cluster_bytes;
            assert_eq!(row, &bytes[start..start + cluster_bytes]);
        }
        assert_eq!(map.cluster_pvs(-1), map.cluster_pvs(0));
        assert_eq!(map.cluster_pvs(clusters as i32), map.cluster_pvs(0));
        assert_ne!(map.cluster_pvs(0), map.cluster_pvs((clusters / 2) as i32));
        assert_eq!(map.entity_bytes().len(), expected.entity_bytes);
        assert!(map.entity_string().contains("\"classname\" \"worldspawn\""));

        let queries = queries(&map, 12_000);
        let mut totals = [0; 4];
        std::thread::scope(|scope| {
            let jobs: Vec<_> = queries
                .chunks(3000)
                .map(|chunk| {
                    let map = &map;
                    scope.spawn(move || {
                        let mut totals = [0; 4];
                        for query in chunk {
                            let context = (expected.fixture.1, query);
                            let trace = query.trace(map);
                            assert_trace_bits(trace, query.scalar(map), context);
                            let sight = map.sight_trace(
                                query.start,
                                query.end,
                                query.mins,
                                query.maxs,
                                query.model,
                                query.mask,
                            );
                            let scalar_sight = map.sight_trace_scalar(
                                query.start,
                                query.end,
                                query.mins,
                                query.maxs,
                                query.model,
                                query.mask,
                            );
                            assert_eq!(sight, scalar_sight, "{context:?}");
                            let contents = map.point_contents(query.start, query.model);
                            assert_eq!(
                                contents,
                                map.point_contents_scalar(query.start, query.model),
                                "{context:?}"
                            );
                            assert!(
                                map.leaves()
                                    .get(map.point_leafnum(query.start) as usize)
                                    .is_some()
                            );
                            totals[0] += usize::from(trace.fraction < 1.0);
                            totals[1] += usize::from(trace.startsolid);
                            totals[2] += usize::from(!sight);
                            totals[3] += usize::from(contents != 0);
                        }
                        totals
                    })
                })
                .collect();
            for job in jobs {
                for (total, hits) in totals.iter_mut().zip(job.join().unwrap()) {
                    *total += hits;
                }
            }
        });
        assert!(
            totals
                .iter()
                .all(|&total| total > 100 && total < queries.len())
        );
        println!(
            "{} v{}: {} queries ({} hits, {} startsolid, {} blocked sight, {} nonempty points)",
            expected.fixture.1,
            map.version(),
            queries.len(),
            totals[0],
            totals[1],
            totals[2],
            totals[3]
        );
    }
}
