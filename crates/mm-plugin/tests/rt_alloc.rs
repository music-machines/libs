//! The audio-thread side of a hosted plugin allocates and frees nothing, while
//! it is running and after it has failed.

mod common;

use common::*;
use mm_plugin::{Config, PluginEvent, PluginProcessor, Status};
use mm_plugin_test::{GAIN_ID, MULTI_ID, PARAM_GAIN, TRANSPOSE_ID};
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

#[test]
fn reading_extra_outputs_and_midi_does_not_allocate() {
    let fixture = Fixture::new("alloc-multi");
    let config = Config::offline(RATE, BLOCK);
    // Dropping a `Plugin` stops it, so keep both.
    let (multi, transpose) = (
        fixture.load(MULTI_ID, &config),
        fixture.load(TRANSPOSE_ID, &config),
    );
    let (multi, transpose) = (&multi.processor(), &transpose.processor());
    let mut buffers: [Vec<f32>; 4] = std::array::from_fn(|_| vec![0.0; BLOCK]);
    let mut notes = 0;
    for key in 0..50 {
        let note = PluginEvent::NoteOn {
            channel: 0,
            key,
            velocity: 100,
        };
        let allocations = count_allocations(|| {
            let [in_l, in_r, out_l, out_r] = &mut buffers;
            for processor in [multi, transpose] {
                processor.push_event(5, note);
                processor.process(in_l, in_r, out_l, out_r);
            }
            multi.read_output(0, out_l, out_r);
            transpose.take_midi(|_, _| notes += 1);
        });
        assert_eq!(allocations, 0);
    }
    assert_eq!(notes, 50);
}
