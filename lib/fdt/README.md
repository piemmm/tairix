# tairix-fdt

The one flattened-device-tree (DTB) reader, for the Devicetree Specification
v0.4 layout. Every port whose firmware hands it a device tree builds its
platform discovery on it; the architecture-specific queries (PSCI method,
timer interrupts) stay in each port.

## API

- `Fdt::new` validates a borrowed blob; its readers walk the tree without
  copying: `nodes`, `operational_nodes` and `nodes_in_use` (the nodes whose
  `status`, and their ancestors', lets them be used), `find_compatible`,
  `node_by_phandle`, `property`, the enabled memory regions, the CPUs that
  may be started, `timebase_frequency`, `chosen_rng_seed`,
  `boot_cpu_compatible`. The node and property iterators end at the first
  malformed token.
- `phandle_args` walks a phandle-and-specifier list (`dmas`, `iommus`), each
  entry framed by its provider's cell count.
- `IdMap` reads an id map (`iommu-map` or `msi-map`, with its mask), refused
  whole when it does not decode; `pci` gives each generic host its
  `iommu_map`, and `pci::bridge_windows` reads the windows a PCI host bridge
  forwards, each translated through the buses above it.
- `iommu` marks a translation unit (`iommu_cells`), reads a one-cell
  specifier's stream id, and the `iommu-addresses` windows a master's
  `memory-region` regions ask its translation to keep.
- `supply` resolves a consumer's `<name>-supply` regulator and decodes the
  two GPIO-switched shapes: a `regulator-gpio` selecting voltage `states`
  (`gpio_selected_regulator`) and a `regulator-fixed` with an enable line
  (`gpio_enabled_regulator`).
- `bus` translates addresses through the tree's `ranges` and `dma-ranges`:
  `translate` carries a window across a bus only whole, and refuses one
  whose end passes the address space on either side; `translated_reg`;
  `dma_ranges` refuses more than `MAX_DMA_WINDOWS` entries, or two sending
  one bus address to different places; `dma_reach` composes every bus above
  a node, the root included, an absent `dma-ranges` passing addresses
  through. `placed_nodes` walks the nodes a consumer may use with the buses
  above each, so the node last yielded has its `reg` translated and its DMA
  reach composed, and nothing stays placed once the walk ends;
  `scan_translated` is the early-returning walk over every node.
- `read_int_cells` reads a one- or two-cell integer property.
- `write` (feature `writer`) writes a tree, for a build tool emitting one for
  firmware: `FdtWriter` lays out the header, an empty reservation map, the
  structure and the strings, each name stored once, and `finish` refuses a
  tree that does not nest into one root or holds a NUL in a name.
- `fixture` (feature `test-fixtures`) builds the trees the ports' discovery
  tests read, with the same writer.

## Design

- `no_std`, and allocation-free outside the writer.
- The blob comes from firmware and is untrusted: every read is bounds-checked
  and a malformed tree is refused with `FdtError`. `fuzz_fdt`
  (`tests/fuzz_fdt.rs`) drives mutated and truncated trees through every
  reader.

## Stability

Tier: `experimental`.
