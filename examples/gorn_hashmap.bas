func main() -> i64 {
  let m: GMap
  gorn_containers.bmap_new(m)
  gorn_containers.bmap_put(m, 3, 30)
  gorn_containers.bmap_put(m, 5, 50)
  let ok = 0
  if gorn_containers.bmap_len(m) == 2 { ok = ok + 1 }
  if gorn_containers.bmap_get(m, 3) == 30 { ok = ok + 2 }
  if gorn_containers.bmap_has(m, 5) == 1 { ok = ok + 4 }
  gorn_containers.bmap_free(m)
  return ok
}
