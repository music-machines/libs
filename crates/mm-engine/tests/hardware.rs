//! Sends to other output channels, through a mock device with four.

use mm_engine::{
    open_with_settings, AudioDevices, AudioSettings, Backend, Config, HardwareOuts, Mock,
};
use mm_graph::{Buf, GraphBuilder, Node};

/// Plays a steady level on output channels 2 and 3, nothing on its output.
struct Sends(HardwareOuts);

impl Node for Sends {
    fn process(&mut self, _input: &Buf, output: &mut Buf, frames: usize) {
        output.l[..frames].fill(0.5);
        output.r[..frames].fill(-0.25);
        self.0.add_pair(2, 3, output, frames, 1.0);
        self.0.add(2, &output.l, frames, 0.5);
        output.l[..frames].fill(0.0);
        output.r[..frames].fill(0.0);
    }
}

#[test]
fn a_node_sends_to_channels_the_output_does_not_use() {
    let mut device = Mock::device("Interface", true);
    device.channels = 4;
    let mock = Mock::new(AudioDevices {
        outputs: vec![device],
        inputs: vec![],
    });
    let (mut player, _) = open_with_settings(
        &mock,
        &AudioSettings::default(),
        &Config::new(),
        &mut |_| {
            let mut g = GraphBuilder::new();
            let bus = g.add(mm_graph::Bus);
            Ok(g.compile(bus, 64)?)
        },
    )
    .unwrap();
    assert_eq!(player.info.channels, 4);
    let mut g = GraphBuilder::new();
    let sends = g.add(Sends(player.graph.hardware()));
    player.graph.publish(g.compile(sends, 64).unwrap());

    let mut out = vec![9.0f32; 4 * 200];
    mock.step(&mut out);
    // More than one graph block: every frame has it, once.
    for frame in out.as_chunks::<4>().0 {
        assert_eq!(*frame, [0.0, 0.0, 0.75, -0.25]);
    }
    let _ = mock.devices();
}
