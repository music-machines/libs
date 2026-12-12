//! The audio-thread side of a hosted plugin allocates and frees nothing, while
//! it is running and after it has failed.

mod common;

use common::*;
use mm_plugin::{Config, PluginEvent, PluginProcessor, Status};
use mm_plugin_test::{GAIN_ID, PARAM_GAIN};
use mm_testing::{count_allocations, CountingAllocator};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

fn run(processor: &PluginProcessor, buffers: &mut [Vec<f32>; 4]) -> u64 {
    let [in_l, in_r, out_l, out_r] = buffers;
    count_allocations(|| {
        processor.push_event(
            3,
            PluginEvent::Param {
                id: PARAM_GAIN,
                value: 0.5,
            },
        );
        processor.process(in_l, in_r, out_l, out_r);
    })
}

#[test]
fn processing_does_not_allocate() {
    assert!(count_allocations(|| drop(Vec::<u8>::with_capacity(1))) > 0);
    let fixture = Fixture::new("alloc");
    let mut buffers = std::array::from_fn(|_| vec![0.5; BLOCK]);
    for config in [Config::realtime(RATE, BLOCK), Config::offline(RATE, BLOCK)] {
        let plugin = fixture.load(GAIN_ID, &config);
        let processor = plugin.processor();
        for _ in 0..50 {
            assert_eq!(run(&processor, &mut buffers), 0);
        }
        drop(plugin);
        assert_eq!(processor.status(), Status::Stopped);
        assert_eq!(run(&processor, &mut buffers), 0);
    }
}
