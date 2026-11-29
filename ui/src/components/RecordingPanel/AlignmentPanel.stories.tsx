import type { Meta, StoryObj } from "@storybook/react-vite";
import { AlignmentPanel } from "./AlignmentPanel";

const meta = {
  title: "Components/Room/AlignmentPanel",
  component: AlignmentPanel,
  parameters: { layout: "centered" },
  decorators: [
    (Story) => (
      <div style={{ width: "208px", background: "var(--color-bg-secondary)", padding: "16px" }}>
        <Story />
      </div>
    ),
  ],
  tags: ["autodocs"],
  args: {
    status: {
      on: false,
      reference: "self",
      reference_peer: null,
      extra_ms: 0,
      own_manual_ms: 0,
      own_delay_ms: null,
      latest_ms: null,
      voices: [],
    },
    participants: [
      { id: "me", name: "Mio" },
      { id: "a", name: "Aki" },
      { id: "b", name: "A participant with a rather long name" },
    ],
    ownId: "me",
    onChange: () => {},
  },
} satisfies Meta<typeof AlignmentPanel>;

export default meta;
type Story = StoryObj<typeof meta>;

export const Off: Story = {};

export const On: Story = {
  args: {
    status: {
      on: true,
      reference: "self",
      reference_peer: null,
      extra_ms: 20,
      own_manual_ms: 0,
      own_delay_ms: 42,
      latest_ms: 63,
      voices: [],
    },
  },
};

export const LinedUpToSomeone: Story = {
  args: {
    status: {
      on: true,
      reference: "peer",
      reference_peer: "b",
      extra_ms: 0,
      own_manual_ms: 0,
      own_delay_ms: 17.5,
      latest_ms: 63,
      voices: [],
    },
  },
};

export const Refused: Story = {
  args: { error: "600 ms is not between 0 and 500" },
};
