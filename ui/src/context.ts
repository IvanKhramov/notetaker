import { createContext, useContext } from "react";
import type { Bridge } from "./api/bridge";
import type {
  Appointment,
  Library,
  Meeting,
  Page,
  Preferences,
  Recording,
  Task,
} from "./model";

export interface Workspace {
  api: Bridge;
  library: Library;
  tasks: Task[];
  page: Page;
  folder: string;
  current?: Meeting;
  recording?: Recording;
  canBack: boolean;
  canForward: boolean;
  back: () => void;
  forward: () => void;
  calendarBusy?: boolean;
  refreshCalendar?: () => void;
  ignoreCalendarEvent: (title: string) => void;
  go: (p: Page, folder?: string) => void;
  open: (id: string, segment?: string) => void;
  showExample: () => void;
  person: (name: string) => void;
  prepare: (event: Appointment) => void;
  create: (
    event?: Appointment,
    notes?: string,
    record?: boolean,
    openCallLink?: boolean,
  ) => void;
  save: (m: Meeting, changes: Partial<Meeting>) => void;
  settings: (changes: Partial<Preferences>) => void;
  addFolder: (name: string) => void;
  trash: (m: Meeting) => void;
  trashMany: (meetings: Meeting[]) => void;
  deleteAudio: (m: Meeting) => void;
  setRetentionDays: (days: number | null) => void;
  merge: (m: Meeting) => void;
  copy: (text: string) => void;
  notify: (text: string) => void;
  error: (e: unknown) => void;
}
export const Context = createContext<Workspace | null>(null);
export const useWorkspace = () => useContext(Context)!;
