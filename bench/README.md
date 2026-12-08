# Bench

`lasair bench --out bench/results/<machine>.json` runs the standard performance suite (PRD §8, FR-H4) and writes `lasair-bench/1` JSON. M0 measures start-up only (`startup.registry`, `startup.gpu_device`); each milestone adds the PT-n cases it is accountable for. Results are git-ignored; commit reference runs deliberately with `git add -f`.

`lasair bench --only <prefix>` runs only the cases whose ID starts with the prefix (start-up cases always run), for measuring one change: `--only pnt.normals`.

The neighbour case (`pnt.normals_1m`, audit R14, PRD A111) cooks random points in a unit box through Normals at radius 0.02 every frame, at 250,000 and 1M points, and reports p50 frame time with and without Normals over 48 frames, plus a hash of `N`: a change to the grid or the search that keeps the hash gives the same bytes.

The PT-12 Boolean case (`pt12.boolean_100k`) subtracts two offset spheres of about 100k triangles each with the shipped Manifold Boolean (PRD A74), 5 runs, and reports p50 and max against the ≤ 150 ms target.
